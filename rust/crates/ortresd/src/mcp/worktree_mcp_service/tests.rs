// `WorktreeMcpService.test.ts`.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};

use ortres_orchestration::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult};
use ortres_orchestration::thread_launch_service::CreatedWorktree;
use ortres_orchestration::thread_management_service::ThreadManagementFailure;
use pretty_assertions::assert_eq;
use tokio::sync::Notify;

use super::host::ServerWorktreeGit;
use super::*;
use crate::git_workflow_service::RemoteTrackingCommit;
use crate::layout_command_approvals::TaskFolderError;
use crate::orchestrator_host_ports::launch_git::LaunchedGit;
use crate::project::project_setup_script_runner::ProjectSetupScriptRunnerResultStarted;
use crate::server_git_workflow::testkit::{server_git, vcs_state};
use crate::workspace::task_folders::testkit::World;
use crate::workspace::task_folders::{CreatedTaskFolder, TaskFolderPlan};
use futures::future::BoxFuture;

const THREAD: &str = "thread-worktree-test";
const PROJECT: &str = "project-worktree-test";
const ROOT: &str = "/repo/project";

pub(crate) fn scope(capabilities: &[McpCapability]) -> McpInvocationScope {
    McpInvocationScope {
        environment_id: "environment-worktree-test".to_owned(),
        capabilities: capabilities.iter().copied().collect::<HashSet<_>>(),
        issued_at: 1.0,
        request_namespace: "provider-session-worktree-test".to_owned(),
        thread: Some(McpThreadCaller {
            thread_id: THREAD.to_owned(),
            provider_session_id: "provider-session-worktree-test".to_owned(),
            provider_instance_id: "claudeAgent".to_owned(),
            subagent: false,
        }),
        client: None,
        linked_environments: None,
        runtime_mode_ceiling: None,
        workflows: false,
        origin: None,
        forge: None,
    }
}

pub(crate) fn thread(overrides: &Value) -> Value {
    let mut thread = json!({
        "id": THREAD,
        "projectId": PROJECT,
        "title": "Worktree test thread",
        "runtimeMode": "full-access",
        "interactionMode": "default",
        "branch": null,
        "worktreePath": null,
        "archivedAt": null,
        "deletedAt": null,
    });
    for (key, value) in overrides.as_object().into_iter().flatten() {
        thread[key] = value.clone();
    }
    thread
}

pub(crate) fn project(root: &str) -> Project {
    Project {
        id: PROJECT.to_owned(),
        title: "Worktree test project".to_owned(),
        workspace_root: root.to_owned(),
        repository_identity: None,
        favicon_path: None,
        default_model_selection: None,
        default_thread_env_mode: None,
        auto_pull: false,
        project_icon: None,
        scripts: Vec::new(),
        tracked_folders: Vec::new(),
        pinned_at: None,
        archived_at: None,
        created_at: "2026-01-01T00:00:00.000Z".to_owned(),
        updated_at: "2026-01-01T00:00:00.000Z".to_owned(),
        deleted_at: None,
    }
}

/// Held until released, with a word once someone waits.
#[derive(Default)]
pub(crate) struct Gate {
    entered: Notify,
    released: Notify,
}

impl Gate {
    async fn pass(&self) {
        self.entered.notify_one();
        self.released.notified().await;
    }
}

#[derive(Clone, Copy, PartialEq, Default)]
pub(crate) enum Dispatch {
    #[default]
    Succeeds,
    Fails,
    Dies,
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) enum Setup {
    #[default]
    Started,
    NoScript,
    Dies,
}

/// Every mocked service, with what was asked of it.
#[derive(Default)]
pub(crate) struct Mocks {
    pub thread: Value,
    /// What the reads after the first one answer, when it differs.
    pub rechecked: Mutex<VecDeque<Result<Value, ()>>>,
    pub reads: AtomicUsize,
    pub dispatch: Dispatch,
    pub dispatch_gate: Option<Arc<Gate>>,
    pub dispatched: Mutex<Vec<Value>>,
    pub setup: Setup,
    pub setup_runs: Mutex<Vec<String>>,
    pub taken_at: Option<Option<String>>,
    pub base_missing: bool,
    pub create_gate: Option<Arc<Gate>>,
    pub calls: Mutex<Vec<String>>,
    pub listed_in: Mutex<Vec<String>>,
    /// The Git call that this server leaves to Node: `status` or `create`.
    pub hand_back_at: Option<&'static str>,
}

impl Mocks {
    fn call(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }

    fn hands_back(&self, call: &str) -> Result<(), String> {
        if self.hand_back_at != Some(call) {
            return Ok(());
        }
        // What `ServerGitWorkflow` says where Git leaves a request to Node.
        Err("Git command failed in test (/repo): Git could not be started, or the project's folder or t3.json is written in a way this server does not read.".to_owned())
    }

    pub fn calls(&self, prefix: &str) -> Vec<String> {
        let calls = self.calls.lock().unwrap();
        calls
            .iter()
            .filter(|call| call.starts_with(prefix))
            .cloned()
            .collect()
    }
}

impl WorktreeThreads for Mocks {
    fn get_thread<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Value, OrchestratorError>> {
        let first = self.reads.fetch_add(1, Ordering::SeqCst) == 0;
        let later = (!first)
            .then(|| self.rechecked.lock().unwrap().pop_front())
            .flatten();
        let answer = match later {
            Some(Ok(thread)) => Ok(thread),
            Some(Err(())) => Err(OrchestratorError::Dispatch {
                command_id: "command:test:recheck".to_owned(),
                command_type: "thread.metadata.update".to_owned(),
                cause: None,
            }),
            None if self.thread.is_null() => Err(OrchestratorError::Projection {
                thread_id: thread_id.to_owned(),
                cause: None,
            }),
            None => Ok(self.thread.clone()),
        };
        futures::future::ready(answer).boxed()
    }

    fn dispatch<'a>(
        &'a self,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>> {
        self.dispatched.lock().unwrap().push(command.clone());
        async move {
            if let Some(gate) = &self.dispatch_gate {
                gate.pass().await;
            }
            match self.dispatch {
                Dispatch::Succeeds => Ok(OrchestratorV2DispatchResult {
                    sequence: 1,
                    stored_events: Vec::new(),
                    replayed: false,
                }),
                Dispatch::Fails => Err(ThreadManagementFailure::Defect(Arc::new(
                    std::io::Error::other("simulated dispatch failure"),
                ))),
                Dispatch::Dies => panic!("dispatch defect"),
            }
        }
        .boxed()
    }
}

impl WorktreeProjects for Mocks {
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Project>, String>> {
        let found = (project_id == PROJECT).then(|| project(ROOT));
        futures::future::ready(Ok(found)).boxed()
    }
}

fn done<'a, T: Send + 'a>(value: T) -> BoxFuture<'a, T> {
    futures::future::ready(value).boxed()
}

impl WorktreeGit for Mocks {
    fn local_status<'a>(&'a self, _cwd: &'a str) -> BoxFuture<'a, Result<Value, String>> {
        let status = json!({ "isRepo": true, "refName": "dev" });
        done(self.hands_back("status").map(|()| status))
    }

    fn list_local_branch_names<'a>(
        &'a self,
        _cwd: &'a str,
    ) -> BoxFuture<'a, Result<Vec<String>, String>> {
        let mut names = vec!["dev".to_owned()];
        if self.taken_at.is_some() {
            names.extend(["feature/taken".to_owned(), "feature/taken-idle".to_owned()]);
        }
        done(Ok(names))
    }

    fn checkout_of<'a>(
        &'a self,
        _cwd: &'a str,
        _branch: &'a str,
    ) -> BoxFuture<'a, Option<Option<String>>> {
        done(self.taken_at.clone())
    }

    fn fetch_worktree_base_commit<'a>(
        &'a self,
        _cwd: &'a str,
        ref_name: &'a str,
    ) -> BoxFuture<'a, Result<Option<RemoteTrackingCommit>, String>> {
        self.call(format!("fetch {ref_name}"));
        done(Ok((!self.base_missing).then(|| RemoteTrackingCommit {
            commit_sha: "abc123".to_owned(),
            remote_ref_name: "origin/dev".to_owned(),
        })))
    }

    fn create_worktree<'a>(
        &'a self,
        _cwd: &'a str,
        ref_name: &'a str,
        new_ref_name: &'a str,
        base_ref_name: &'a str,
    ) -> BoxFuture<'a, Result<CreatedWorktree, String>> {
        self.call(format!("create {ref_name} {new_ref_name} {base_ref_name}"));
        async move {
            if let Some(gate) = &self.create_gate {
                gate.pass().await;
            }
            self.hands_back("create")?;
            Ok(CreatedWorktree {
                path: format!("/worktrees/project/{new_ref_name}"),
                ref_name: new_ref_name.to_owned(),
            })
        }
        .boxed()
    }

    fn remove_worktree<'a>(
        &'a self,
        cwd: &'a str,
        path: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        self.call(format!("remove {cwd} {path}"));
        done(Ok(()))
    }

    fn delete_local_branch<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
    ) -> BoxFuture<'a, Result<(), String>> {
        self.call(format!("delete {cwd} {ref_name}"));
        done(Ok(()))
    }

    fn list_refs(&self, payload: Value) -> BoxFuture<'_, Option<Result<Value, String>>> {
        let cwd = payload["cwd"].as_str().unwrap().to_owned();
        self.listed_in.lock().unwrap().push(cwd);
        done(Some(Ok(json!({ "refs": [] }))))
    }

    fn refresh_status(&self, _cwd: &str) {}
}

impl WorktreeSetupScripts for Mocks {
    fn run_for_thread(
        &self,
        input: ProjectSetupScriptRunnerInput,
    ) -> BoxFuture<'_, Result<ProjectSetupScriptRunnerResult, String>> {
        self.setup_runs
            .lock()
            .unwrap()
            .push(input.worktree_path.clone());
        async move {
            match self.setup {
                Setup::Dies => panic!("setup runner defect"),
                Setup::NoScript => Ok(ProjectSetupScriptRunnerResult::NoScript),
                Setup::Started => Ok(ProjectSetupScriptRunnerResult::Started(
                    ProjectSetupScriptRunnerResultStarted {
                        script_id: "setup".to_owned(),
                        script_name: "Setup".to_owned(),
                        script_command: "vp install".to_owned(),
                        terminal_id: "setup-terminal".to_owned(),
                        cwd: input.worktree_path,
                        r#async: false,
                        completion: None,
                    },
                )),
            }
        }
        .boxed()
    }
}

/// A project that tracks no repositories and declares no layout.
impl WorktreeTaskFolders for Mocks {
    fn plan<'a>(
        &'a self,
        _project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<TaskFolderPlan>, TaskFolderError>> {
        done(Ok(None))
    }

    fn create(
        &self,
        _input: CreateTaskFolder,
    ) -> BoxFuture<'_, Result<CreatedTaskFolder, TaskFolderError>> {
        unreachable!("no plan, so no task folder")
    }

    fn remove<'a>(
        &'a self,
        _root: &'a str,
        _delete_branch: &'a str,
        _project_commands: ProjectCommandsNow,
    ) -> BoxFuture<'a, Result<(), TaskFolderError>> {
        unreachable!("no plan, so no task folder")
    }
}

struct Settings(Value);

impl ServerSettingsService for Settings {
    fn get_settings(&self) -> BoxFuture<'_, Result<Value, Value>> {
        done(Ok(self.0.clone()))
    }

    fn update_settings(&self, _patch: Value) -> BoxFuture<'_, Result<Value, Value>> {
        unreachable!("a handoff changes no setting")
    }
}

pub(crate) fn deps(mocks: &Arc<Mocks>, settings: Value) -> WorktreeMcpServiceDeps {
    WorktreeMcpServiceDeps {
        threads: Arc::clone(mocks) as _,
        projects: Arc::clone(mocks) as _,
        settings: Arc::new(Settings(settings)),
        git: Arc::clone(mocks) as _,
        setup_scripts: Arc::clone(mocks) as _,
        task_folders: Arc::clone(mocks) as _,
        max_runtime_mode: None,
    }
}

struct Harness {
    mocks: Arc<Mocks>,
    service: Arc<WorktreeMcpService>,
}

fn harness_with(mocks: Mocks, settings: Value) -> Harness {
    let mocks = Arc::new(mocks);
    let service = Arc::new(WorktreeMcpService::new(deps(&mocks, settings)));
    Harness { mocks, service }
}

fn harness(mocks: Mocks) -> Harness {
    harness_with(mocks, json!({ "newWorktreesStartFromOrigin": false }))
}

fn mocks() -> Mocks {
    Mocks {
        thread: thread(&json!({})),
        ..Mocks::default()
    }
}

fn input(branch: &str) -> WorktreeMcpHandoffInput {
    WorktreeMcpHandoffInput {
        branch: branch.to_owned(),
        ..WorktreeMcpHandoffInput::default()
    }
}

fn worktree_scope() -> McpInvocationScope {
    scope(&[McpCapability::Preview, McpCapability::Worktree])
}

async fn handoff(
    harness: &Harness,
    input: WorktreeMcpHandoffInput,
) -> Result<WorktreeMcpHandoffResult, WorktreeMcpError> {
    harness.service.handoff(&worktree_scope(), input).await
}

fn code(result: Result<WorktreeMcpHandoffResult, WorktreeMcpError>) -> &'static str {
    match result {
        Err(WorktreeMcpError::Failure(failure)) => failure.code,
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[tokio::test]
async fn commits_the_continuation_with_the_thread_binding() {
    let harness = harness(mocks());
    let request = WorktreeMcpHandoffInput {
        continuation_prompt: Some("Keep going.".to_owned()),
        ..input("feature/continue")
    };
    let result = handoff(&harness, request).await.unwrap();
    assert_eq!(
        result.continuation,
        WorktreeMcpContinuationStatus::Scheduled { delivery: "queued" }
    );
    let dispatched = harness.mocks.dispatched.lock().unwrap();
    assert_eq!(dispatched.len(), 1);
    assert_eq!(dispatched[0]["type"], "thread.metadata.update");
    assert_eq!(
        dispatched[0]["worktreePath"],
        "/worktrees/project/feature/continue"
    );
    assert_eq!(dispatched[0]["continuation"]["text"], "Keep going.");
}

#[tokio::test]
async fn uses_the_fetched_commit_and_remote_pr_base_for_an_explicit_local_alias() {
    let world = World::new();
    let repository = world.repository("repo");
    let remote = world.path("remote.git");
    world.run(&repository, &["branch", "-m", "stable"]);
    world.run(&repository, &["init", "--bare", &remote]);
    world.run(&repository, &["remote", "add", "upstream", &remote]);
    let remote_head = world.run(&repository, &["rev-parse", "HEAD"]);
    world.run(&repository, &["push", "-u", "upstream", "stable:release"]);
    world.run(
        &repository,
        &["commit", "--allow-empty", "-m", "local only"],
    );
    let settings = Arc::clone(&world.settings) as _;
    let git = Arc::new(server_git(
        &vcs_state(),
        &world.sql,
        settings,
        &world.worktrees_dir,
    ));
    let mocks = Arc::new(mocks());
    let mut services = deps(&mocks, json!({}));
    services.git = Arc::new(ServerWorktreeGit {
        creations: Arc::new(LaunchedGit::new(Arc::clone(&git))),
        git,
    });
    services.projects = Arc::new(OneProject(repository.clone()));
    let service = Arc::new(WorktreeMcpService::new(services));
    let request = WorktreeMcpHandoffInput {
        base_ref: Some("stable".to_owned()),
        start_from_origin: Some(true),
        run_setup_script: Some(false),
        ..input("feature/from-remote")
    };
    let result = service.handoff(&worktree_scope(), request).await.unwrap();
    assert!(result.started_from_origin);
    assert_eq!(result.setup_script, WorktreeMcpSetupScriptStatus::Skipped);
    let head = world.run(&result.worktree_path, &["rev-parse", "HEAD"]);
    assert_eq!(head.trim(), remote_head.trim());
    let key = "branch.feature/from-remote.t3-merge-base-ref";
    let base = world.run(&repository, &["config", key]);
    assert_eq!(base, "refs/remotes/upstream/release");
}

struct OneProject(String);

impl WorktreeProjects for OneProject {
    fn get_by_id<'a>(
        &'a self,
        _project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Project>, String>> {
        done(Ok(Some(project(&self.0))))
    }
}

#[tokio::test]
async fn leaves_to_node_what_git_hands_back_before_anything_is_written() {
    for call in ["status", "create"] {
        let harness = harness(Mocks {
            hand_back_at: Some(call),
            ..mocks()
        });
        let result = handoff(&harness, input("feature/left-to-node")).await;
        assert_eq!(
            result.unwrap_err(),
            WorktreeMcpError::DeferredTool,
            "{call}"
        );
        assert!(harness.mocks.dispatched.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn fails_when_the_thread_is_already_attached_to_a_worktree() {
    let attached = json!({
        "branch": "feature/existing",
        "worktreePath": "/worktrees/project/existing",
    });
    let harness = harness(Mocks {
        thread: thread(&attached),
        ..Mocks::default()
    });
    let result = handoff(&harness, input("feature/second")).await;
    assert_eq!(code(result), "already_in_worktree");
    assert!(harness.mocks.calls("create").is_empty());
}

#[tokio::test]
async fn rejects_an_existing_branch_with_an_actionable_error_naming_its_checkout() {
    let harness = harness(Mocks {
        taken_at: Some(Some("/elsewhere/checkout".to_owned())),
        ..mocks()
    });
    let result = handoff(&harness, input("feature/taken")).await;
    assert_eq!(
        result,
        Err(failure(
            "invalid_request",
            "Branch 'feature/taken' already exists and is checked out at '/elsewhere/checkout'. Choose a different branch name, or delete the existing branch and its worktree first.",
        )
        .into()),
    );
    assert!(harness.mocks.calls("").is_empty());
}

#[tokio::test]
async fn does_not_trip_the_pre_flight_on_similarly_named_branches() {
    let harness = harness(Mocks {
        taken_at: Some(None),
        ..mocks()
    });
    let result = handoff(&harness, input("feature/take")).await.unwrap();
    assert_eq!(result.branch, "feature/take");
    assert_eq!(harness.mocks.calls("create").len(), 1);
}

#[tokio::test]
async fn falls_back_to_the_local_base_when_no_remote_holds_it() {
    let harness = harness(Mocks {
        base_missing: true,
        ..mocks()
    });
    let request = WorktreeMcpHandoffInput {
        base_ref: Some("dev".to_owned()),
        start_from_origin: Some(true),
        ..input("feature/local-fallback")
    };
    let result = handoff(&harness, request).await.unwrap();
    assert_eq!(
        harness.mocks.calls("create"),
        ["create dev feature/local-fallback dev"]
    );
    assert!(!result.started_from_origin);
}

#[tokio::test]
async fn defaults_start_from_origin_to_the_project_s_override() {
    let settings = json!({
        "newWorktreesStartFromOrigin": false,
        "projectSettingsFolded": true,
        "projectSettingsOverrides": { PROJECT: { "newWorktreesStartFromOrigin": true } },
    });
    let harness = harness_with(mocks(), settings);
    let result = handoff(&harness, input("feature/project-origin"))
        .await
        .unwrap();
    assert_eq!(harness.mocks.calls("fetch"), ["fetch dev"]);
    assert!(result.started_from_origin);
}

#[tokio::test]
async fn removes_the_created_worktree_when_the_thread_update_dies_with_a_defect() {
    for dispatch in [Dispatch::Dies, Dispatch::Fails] {
        let harness = harness(Mocks {
            dispatch,
            ..mocks()
        });
        let result = handoff(&harness, input("feature/dispatch-defect")).await;
        assert_eq!(code(result), "operation_failed");
        assert_eq!(
            harness.mocks.calls("remove"),
            [format!(
                "remove {ROOT} /worktrees/project/feature/dispatch-defect"
            )]
        );
    }
}

async fn backs_out(recheck: Result<Value, ()>, expected: &str) {
    let harness = harness(Mocks {
        rechecked: Mutex::new(VecDeque::from([recheck])),
        ..mocks()
    });
    let result = handoff(&harness, input("feature/raced")).await;
    assert_eq!(code(result), expected);
    assert_eq!(harness.mocks.calls("create").len(), 1);
    assert_eq!(
        harness.mocks.calls("remove"),
        [format!("remove {ROOT} /worktrees/project/feature/raced")]
    );
    assert_eq!(
        harness.mocks.calls("delete"),
        [format!("delete {ROOT} feature/raced")]
    );
    assert!(harness.mocks.dispatched.lock().unwrap().is_empty());
}

#[tokio::test]
async fn re_checks_attachment_after_creating_the_worktree_and_backs_out_on_a_race() {
    let raced = thread(&json!({ "worktreePath": "/worktrees/project/raced" }));
    backs_out(Ok(raced), "already_in_worktree").await;
}

#[tokio::test]
async fn removes_the_created_worktree_when_the_recheck_read_fails() {
    backs_out(Err(()), "operation_failed").await;
}

#[tokio::test]
async fn backs_out_when_the_thread_is_archived_during_worktree_creation() {
    let archived = thread(&json!({ "archivedAt": "2026-01-02T00:00:00.000Z" }));
    backs_out(Ok(archived), "invalid_request").await;
}

#[tokio::test]
async fn runs_the_setup_script_even_when_interrupted_during_the_binding_dispatch() {
    let gate = Arc::new(Gate::default());
    let harness = harness(Mocks {
        dispatch_gate: Some(Arc::clone(&gate)),
        ..mocks()
    });
    let service = Arc::clone(&harness.service);
    let call = tokio::spawn(async move {
        let request = WorktreeMcpHandoffInput {
            continuation_prompt: Some("Keep going in the worktree.".to_owned()),
            ..input("feature/interrupted")
        };
        service.handoff(&worktree_scope(), request).await
    });
    gate.entered.notified().await;
    call.abort();
    assert!(call.await.unwrap_err().is_cancelled());
    gate.released.notify_one();
    // The guard is given back once the handoff ended.
    while !harness
        .service
        .handoffs_in_flight
        .lock()
        .unwrap()
        .is_empty()
    {
        tokio::task::yield_now().await;
    }
    assert_eq!(harness.mocks.dispatched.lock().unwrap().len(), 1);
    assert_eq!(harness.mocks.setup_runs.lock().unwrap().len(), 1);
    assert!(harness.mocks.calls("remove").is_empty());
}

#[tokio::test]
async fn binds_nothing_when_the_caller_leaves_while_the_worktree_is_made() {
    let gate = Arc::new(Gate::default());
    let harness = harness(Mocks {
        create_gate: Some(Arc::clone(&gate)),
        ..mocks()
    });
    let service = Arc::clone(&harness.service);
    let call = tokio::spawn(async move {
        service
            .handoff(&worktree_scope(), input("feature/left"))
            .await
    });
    gate.entered.notified().await;
    call.abort();
    assert!(call.await.unwrap_err().is_cancelled());
    while !harness
        .service
        .handoffs_in_flight
        .lock()
        .unwrap()
        .is_empty()
    {
        tokio::task::yield_now().await;
    }
    assert!(harness.mocks.dispatched.lock().unwrap().is_empty());
    assert!(harness.mocks.setup_runs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn creates_the_worktree_in_the_managed_directory_even_when_a_call_names_a_path() {
    let arguments = json!({ "branch": "feature/elsewhere", "path": "/home/user/.ssh/checkout" });
    let request = WorktreeMcpHandoffInput::decode(arguments.as_object().unwrap()).unwrap();
    let harness = harness(mocks());
    let result = handoff(&harness, request).await.unwrap();
    assert_eq!(result.worktree_path, "/worktrees/project/feature/elsewhere");
}

#[tokio::test]
async fn releases_the_per_thread_guard_after_a_failed_handoff() {
    let harness = harness(Mocks {
        thread: thread(&json!({ "worktreePath": "/worktrees/project/existing" })),
        ..Mocks::default()
    });
    for branch in ["feature/guard-1", "feature/guard-2"] {
        let result = handoff(&harness, input(branch)).await;
        assert_eq!(code(result), "already_in_worktree");
    }
}

#[tokio::test]
async fn serializes_concurrent_handoffs_for_the_same_thread() {
    let gate = Arc::new(Gate::default());
    let harness = harness(Mocks {
        create_gate: Some(Arc::clone(&gate)),
        ..mocks()
    });
    let service = Arc::clone(&harness.service);
    let first = tokio::spawn(async move {
        service
            .handoff(&worktree_scope(), input("feature/race-1"))
            .await
    });
    gate.entered.notified().await;
    let second = handoff(&harness, input("feature/race-2")).await;
    assert_eq!(code(second), "handoff_in_progress");
    gate.released.notify_one();
    assert!(first.await.unwrap().is_ok());
    assert_eq!(harness.mocks.calls("create").len(), 1);
}

#[tokio::test]
async fn reports_a_setup_script_defect_without_failing_the_handoff() {
    let harness = harness(Mocks {
        setup: Setup::Dies,
        ..mocks()
    });
    let result = handoff(&harness, input("feature/setup-dies"))
        .await
        .unwrap();
    assert_eq!(
        result.setup_script,
        WorktreeMcpSetupScriptStatus::Failed {
            detail: "setup runner defect".to_owned()
        }
    );
    assert_eq!(harness.mocks.dispatched.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn reports_an_attached_thread_s_worktree_and_branch() {
    let attached = json!({
        "worktreePath": "/worktrees/project/existing",
        "branch": "feature/existing",
    });
    let harness = harness_with(
        Mocks {
            thread: thread(&attached),
            ..Mocks::default()
        },
        json!({ "newWorktreesStartFromOrigin": true }),
    );
    let status = harness.service.status(&worktree_scope()).await.unwrap();
    assert_eq!(
        serde_json::to_value(status).unwrap(),
        json!({
            "attached": true,
            "worktreePath": "/worktrees/project/existing",
            "branch": "feature/existing",
            "projectWorkspaceRoot": ROOT,
            "defaultStartFromOrigin": true,
        })
    );
}

#[tokio::test]
async fn lists_refs_from_the_thread_s_worktree_or_the_project_root_once_it_was_removed() {
    let folder = tempfile::tempdir().unwrap();
    let worktree = folder.path().to_str().unwrap().to_owned();
    let removed = folder.path().join("removed");
    let harness = harness(mocks());
    for path in [worktree.as_str(), removed.to_str().unwrap()] {
        let listed = harness
            .service
            .list_refs(Some(path), ROOT, Map::new())
            .await;
        assert!(listed.is_ok());
    }
    assert_eq!(
        *harness.mocks.listed_in.lock().unwrap(),
        [worktree.as_str(), ROOT]
    );
}

#[cfg(unix)]
#[tokio::test]
async fn fails_instead_of_falling_back_when_the_worktree_cannot_be_checked() {
    // Unix only: a path through a file cannot be checked, as ENOTDIR is not "missing".
    let file = tempfile::NamedTempFile::new().unwrap();
    let path = file.path().join("unreadable");
    let harness = harness(mocks());
    let listed = harness
        .service
        .list_refs(path.to_str(), ROOT, Map::new())
        .await;
    assert!(
        matches!(listed, Err(ListRefsError::Failed(_))),
        "{listed:?}"
    );
    assert!(harness.mocks.listed_in.lock().unwrap().is_empty());
}
