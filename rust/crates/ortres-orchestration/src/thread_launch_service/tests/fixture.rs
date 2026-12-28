//! `makeHarness`: the launch service on a real orchestrator, with everything outside answered by
//! the test. Providers never run, and neither does the outbox.
//!
//! ```ignore
//! let harness = Harness::with(Options {
//!     git: FakeGit {
//!         create_worktree: Box::new(|_, progress| {
//!             progress.on_worktree_claimed("/repo-worktrees/feature");
//!             hangs()
//!         }),
//!         ..FakeGit::default()
//!     },
//!     ..Options::default()
//! })
//! .await;
//! let launched = harness.launch(input("command", "thread", Some("Build it"))).await.unwrap();
//! harness.turns().await;
//! assert!(harness.launches.launch.services.setup_tracker.cancel("thread").await);
//! assert_eq!(harness.run(&launched.thread_id).await["status"], "failed");
//! ```

use std::sync::{Arc, Mutex};

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_provider::provider_core::server_id_allocator::IdAllocatorV2;
use ortres_shared::server_settings::{ServerProvider, ServerSettings};
use ortres_store::shell_thread_rows::ShellRowOptions;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};
use tokio::sync::Notify;

use crate::dispatch_mode_limit::{DispatchModesImpl, ProviderInteractionMode, RuntimeMode};
use crate::event_sink::stream::{StreamEvent, StreamInput};
use crate::event_sink::write_effect::WriteCause;
use crate::orchestrator::prelude::{list, text};
use crate::orchestrator::world::services::{WorldOutputSchemas, WorldSettings};
use crate::orchestrator::world::{World, WorldOptions, codex};
use crate::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult, OutputSchemas};
use crate::provider_commit_batch::BoxError;
use crate::run_execution_service::RunExecutionServerSettings;
use crate::thread_launch_service::*;
use crate::thread_management_service::tests::fixture::over_world;
use crate::thread_management_service::{
    ThreadManagementSendInput, ThreadManagementSendMode, ThreadManagementService,
};
use crate::worktree_setup_tracker::{
    self, WorktreeSetupSnapshot, WorktreeSetupStage, WorktreeSetupStageId,
};

/// The project `p` of the world, at [`ROOT`].
pub const PROJECT: &str = "p";
pub const OTHER_PROJECT: &str = "other";
pub const ROOT: &str = "/repo";
/// Where [`FakeGit`] makes every worktree.
pub const WORKTREE: &str = "/repo-worktrees/feature";

type Reply<T> = BoxFuture<'static, Result<T, WriteCause>>;
type Dispatched = Result<OrchestratorV2DispatchResult, ThreadManagementFailure>;
type CreateWorktree = dyn Fn(
        CreateWorktreeInput,
        Arc<dyn CreateWorktreeProgress>,
    ) -> BoxFuture<'static, Result<CreatedWorktree, CreateWorktreeError>>
    + Send
    + Sync;
/// Answers a question about a `cwd`.
type AboutFolder<T> = dyn Fn(&str) -> Reply<T> + Send + Sync;
type FetchBase =
    dyn Fn(&str, &WorktreeBaseRemote) -> Reply<Option<WorktreeBaseCommit>> + Send + Sync;
type Rename = dyn Fn(RenameBranchInput) -> Reply<String> + Send + Sync;
/// Answers a question about `(cwd, name)`.
type Named<T> = dyn Fn(&str, &str) -> Reply<T> + Send + Sync;
type Intercept =
    dyn Fn(Value, Arc<ThreadManagementService>) -> BoxFuture<'static, Dispatched> + Send + Sync;

/// `Effect.succeed`.
pub fn now<T: Send + 'static>(value: T) -> BoxFuture<'static, T> {
    Box::pin(async move { value })
}

/// `Effect.succeed` of a step that can fail.
pub fn ok<T: Send + 'static>(value: T) -> Reply<T> {
    now(Ok(value))
}

/// `Effect.fail(new Error(message))`.
pub fn fails<T: Send + 'static>(message: &'static str) -> Reply<T> {
    now(Err(message.into()))
}

/// `Effect.never`.
pub fn hangs<T: Send + 'static>() -> BoxFuture<'static, T> {
    Box::pin(futures::future::pending())
}

fn unused<T>(member: &str) -> T {
    panic!("{member} is not mocked")
}

/// `Deferred.succeed(entered)`, then `Deferred.await(allow)`, as a setup script that starts none.
pub fn held_setup(entered: &Arc<Notify>, allow: &Arc<Notify>) -> Box<RunSetup> {
    let (entered, allow) = (Arc::clone(entered), Arc::clone(allow));
    Box::new(move |_| {
        let (entered, allow) = (Arc::clone(&entered), Arc::clone(&allow));
        Box::pin(async move {
            entered.notify_one();
            allow.notified().await;
            Ok(None)
        })
    })
}

/// What the launch asked of the services outside, in order.
#[derive(Default)]
pub struct Calls {
    pub created_worktrees: Mutex<Vec<CreateWorktreeInput>>,
    /// The `cwd`, the ref and the remote of `fetchWorktreeBaseCommit`.
    pub fetched_bases: Mutex<Vec<(String, String, WorktreeBaseRemote)>>,
    /// The paths.
    pub removed_worktrees: Mutex<Vec<String>>,
    pub deleted_branches: Mutex<Vec<String>>,
    pub renamed_branches: Mutex<Vec<RenameBranchInput>>,
    pub generated_names: Mutex<Vec<GenerateBranchName>>,
    /// The thread, the worktree path, and whether the end of the script is observed.
    pub setups: Mutex<Vec<(String, String, bool)>>,
    /// The thread and the terminal.
    pub closed_terminals: Mutex<Vec<(String, String)>>,
}

/// `Layer.mock(GitWorkflowService)`. The first parameter of a question is always the `cwd`.
pub struct FakeGit {
    pub repository_root: Box<AboutFolder<Option<String>>>,
    pub has_commit: Box<Named<bool>>,
    pub has_ref_named: Box<Named<bool>>,
    pub local_branch_names: Box<AboutFolder<Vec<String>>>,
    pub current_branch: Box<AboutFolder<Option<String>>>,
    pub primary_remote_name: Box<AboutFolder<String>>,
    pub default_branch_name: Box<Named<Option<String>>>,
    pub worktree_base_remote: Box<Named<Option<WorktreeBaseRemote>>>,
    /// Takes the ref name and the remote.
    pub fetch_worktree_base_commit: Box<FetchBase>,
    pub create_worktree: Box<CreateWorktree>,
    pub remove_worktree: Box<Named<()>>,
    pub delete_local_branch: Box<Named<()>>,
    pub rename_branch: Box<Rename>,
    pub is_git_repository: Box<AboutFolder<bool>>,
}

/// The worktree that `createWorktree` answers with, on the branch it was asked for.
pub fn created(input: &CreateWorktreeInput) -> CreatedWorktree {
    CreatedWorktree {
        path: WORKTREE.to_owned(),
        ref_name: input.new_ref_name.clone(),
    }
}

impl Default for FakeGit {
    fn default() -> Self {
        Self {
            repository_root: Box::new(|_| ok(Some(ROOT.to_owned()))),
            has_commit: Box::new(|_, _| ok(false)),
            has_ref_named: Box::new(|_, _| unused("hasRefNamed")),
            local_branch_names: Box::new(|_| ok(Vec::new())),
            current_branch: Box::new(|_| ok(None)),
            primary_remote_name: Box::new(|_| ok("origin".to_owned())),
            default_branch_name: Box::new(|_, _| ok(Some("main".to_owned()))),
            worktree_base_remote: Box::new(|_, _| {
                ok(Some(WorktreeBaseRemote {
                    remote_name: "origin".to_owned(),
                    branch_name: "main".to_owned(),
                }))
            }),
            fetch_worktree_base_commit: Box::new(|_, _| {
                ok(Some(WorktreeBaseCommit {
                    commit_sha: "remote-main-sha".to_owned(),
                    remote_ref_name: "origin/main".to_owned(),
                }))
            }),
            create_worktree: Box::new(|input, _| now(Ok(created(&input)))),
            remove_worktree: Box::new(|_, _| ok(())),
            delete_local_branch: Box::new(|_, _| ok(())),
            rename_branch: Box::new(|input| ok(input.new_branch)),
            is_git_repository: Box::new(|_| ok(true)),
        }
    }
}

struct RecordedGit {
    git: FakeGit,
    calls: Arc<Calls>,
}

impl LaunchGit for RecordedGit {
    fn repository_root<'a>(&'a self, cwd: &'a str) -> Answer<'a, Option<String>> {
        (self.git.repository_root)(cwd)
    }

    fn has_commit<'a>(&'a self, cwd: &'a str, ref_name: &'a str) -> Answer<'a, bool> {
        (self.git.has_commit)(cwd, ref_name)
    }

    fn has_ref_named<'a>(&'a self, cwd: &'a str, ref_name: &'a str) -> Answer<'a, bool> {
        (self.git.has_ref_named)(cwd, ref_name)
    }

    fn list_local_branch_names<'a>(&'a self, cwd: &'a str) -> Answer<'a, Vec<String>> {
        (self.git.local_branch_names)(cwd)
    }

    fn current_branch<'a>(&'a self, cwd: &'a str) -> Answer<'a, Option<String>> {
        (self.git.current_branch)(cwd)
    }

    fn resolve_primary_remote_name<'a>(&'a self, cwd: &'a str) -> Answer<'a, String> {
        (self.git.primary_remote_name)(cwd)
    }

    fn resolve_default_branch_name<'a>(
        &'a self,
        cwd: &'a str,
        remote_name: &'a str,
    ) -> Answer<'a, Option<String>> {
        (self.git.default_branch_name)(cwd, remote_name)
    }

    fn resolve_worktree_base_remote<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
    ) -> Answer<'a, Option<WorktreeBaseRemote>> {
        (self.git.worktree_base_remote)(cwd, ref_name)
    }

    fn fetch_worktree_base_commit<'a>(
        &'a self,
        cwd: &'a str,
        ref_name: &'a str,
        remote: &'a WorktreeBaseRemote,
    ) -> Answer<'a, Option<WorktreeBaseCommit>> {
        let call = (cwd.to_owned(), ref_name.to_owned(), remote.clone());
        self.calls.fetched_bases.lock().unwrap().push(call);
        (self.git.fetch_worktree_base_commit)(ref_name, remote)
    }

    fn create_worktree<'a>(
        &'a self,
        input: CreateWorktreeInput,
        progress: Arc<dyn CreateWorktreeProgress>,
    ) -> BoxFuture<'a, Result<CreatedWorktree, CreateWorktreeError>> {
        let mut created = self.calls.created_worktrees.lock().unwrap();
        created.push(input.clone());
        (self.git.create_worktree)(input, progress)
    }

    fn remove_worktree<'a>(&'a self, cwd: &'a str, path: &'a str) -> Answer<'a, ()> {
        let mut removed = self.calls.removed_worktrees.lock().unwrap();
        removed.push(path.to_owned());
        (self.git.remove_worktree)(cwd, path)
    }

    fn delete_local_branch<'a>(&'a self, cwd: &'a str, ref_name: &'a str) -> Answer<'a, ()> {
        let mut deleted = self.calls.deleted_branches.lock().unwrap();
        deleted.push(ref_name.to_owned());
        (self.git.delete_local_branch)(cwd, ref_name)
    }

    fn rename_branch(&self, input: RenameBranchInput) -> Answer<'_, String> {
        let mut renamed = self.calls.renamed_branches.lock().unwrap();
        renamed.push(input.clone());
        (self.git.rename_branch)(input)
    }
}

impl LaunchCheckpointStore for RecordedGit {
    fn is_git_repository<'a>(&'a self, cwd: &'a str) -> Answer<'a, bool> {
        (self.git.is_git_repository)(cwd)
    }
}

/// `{ status: "started" }` of a setup script. `completion` answers its exit code.
pub fn started(
    r#async: bool,
    completion: Option<BoxFuture<'static, Option<i64>>>,
) -> StartedSetupScript {
    StartedSetupScript {
        script_name: "Setup".to_owned(),
        script_command: "bun install".to_owned(),
        terminal_id: "setup-setup".to_owned(),
        r#async,
        completion,
    }
}

type RunSetup = dyn Fn(RunSetupScript) -> Reply<Option<StartedSetupScript>> + Send + Sync;

struct RecordedSetups {
    run: Box<RunSetup>,
    calls: Arc<Calls>,
}

impl LaunchSetupScripts for RecordedSetups {
    fn run_for_thread(&self, input: RunSetupScript) -> Answer<'_, Option<StartedSetupScript>> {
        let observed = input.on_output_line.is_some();
        let call = (
            input.thread_id.clone(),
            input.worktree_path.clone(),
            observed,
        );
        self.calls.setups.lock().unwrap().push(call);
        (self.run)(input)
    }
}

struct RecordedTerminals {
    close: Box<Named<()>>,
    calls: Arc<Calls>,
}

impl LaunchTerminals for RecordedTerminals {
    fn close<'a>(&'a self, thread_id: &'a str, terminal_id: &'a str) -> Answer<'a, ()> {
        let call = (thread_id.to_owned(), terminal_id.to_owned());
        self.calls.closed_terminals.lock().unwrap().push(call);
        (self.close)(thread_id, terminal_id)
    }
}

type Generate = dyn Fn(GenerateBranchName) -> Reply<String> + Send + Sync;

struct RecordedNames {
    generate: Box<Generate>,
    calls: Arc<Calls>,
}

impl LaunchTextGeneration for RecordedNames {
    fn generate_branch_name(&self, input: GenerateBranchName) -> Answer<'_, String> {
        let mut generated = self.calls.generated_names.lock().unwrap();
        generated.push(input.clone());
        (self.generate)(input)
    }
}

/// `Layer.mock(ManagedProjectFolders)`.
pub struct FakeManagedFolders {
    /// Whether [`PROJECT`] is Scratch.
    pub is_scratch: bool,
    /// Takes the thread and the text that names the folder.
    pub folder_for_thread: Box<Named<Option<String>>>,
}

impl Default for FakeManagedFolders {
    fn default() -> Self {
        Self {
            is_scratch: false,
            folder_for_thread: Box::new(|_, _| ok(None)),
        }
    }
}

impl LaunchManagedFolders for FakeManagedFolders {
    fn is_scratch_project<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, bool> {
        now(self.is_scratch && project_id == PROJECT)
    }

    fn folder_for_thread<'a>(
        &'a self,
        _project_id: &'a str,
        thread_id: &'a str,
        text: &'a str,
    ) -> Answer<'a, Option<String>> {
        (self.folder_for_thread)(thread_id, text)
    }
}

type Plan = dyn Fn(Option<&[String]>) -> Reply<Option<Box<dyn PlannedTaskFolder>>> + Send + Sync;
type RemoveFolder =
    dyn Fn(String, Option<String>, ProjectCommandsNow) -> Reply<Vec<String>> + Send + Sync;

/// `Layer.mock(TaskFolders)`. Without a plan the project gets single worktrees.
pub struct FakeTaskFolders {
    /// Takes the repositories of the strategy.
    pub plan: Box<Plan>,
    pub rename_branch: Box<Rename>,
    /// Takes the root, the branch to delete, and whether the project's commands may run.
    pub remove: Box<RemoveFolder>,
}

impl Default for FakeTaskFolders {
    fn default() -> Self {
        Self {
            plan: Box::new(|_| ok(None)),
            rename_branch: Box::new(|_| unused("renameBranch")),
            remove: Box::new(|_, _, _| unused("remove")),
        }
    }
}

type CreateFolder = dyn Fn(CreateTaskFolder) -> Reply<CreatedWorktree> + Send + Sync;

/// A `TaskFolderPlan`, for [`FakeTaskFolders::plan`].
pub struct FakePlan {
    pub project_is_repository: bool,
    pub create: Arc<CreateFolder>,
}

impl PlannedTaskFolder for FakePlan {
    fn project_is_repository(&self) -> bool {
        self.project_is_repository
    }

    fn create(&self, input: CreateTaskFolder) -> Answer<'_, CreatedWorktree> {
        (self.create)(input)
    }
}

impl LaunchTaskFolders for FakeTaskFolders {
    fn plan<'a>(
        &'a self,
        _project_id: &'a str,
        repositories: Option<&'a [String]>,
    ) -> Answer<'a, Option<Box<dyn PlannedTaskFolder>>> {
        (self.plan)(repositories)
    }

    fn rename_branch(&self, input: RenameBranchInput) -> Answer<'_, String> {
        (self.rename_branch)(input)
    }

    fn remove<'a>(&'a self, input: RemoveTaskFolder<'a>) -> Answer<'a, Vec<String>> {
        let branch = input.delete_branch.map(str::to_owned);
        (self.remove)(input.root.to_owned(), branch, input.project_commands)
    }

    /// Only a link paired in Full access may have the project's code run.
    fn project_commands_for_link(&self, link_origin: Option<&Value>) -> ProjectCommands {
        match link_origin {
            Some(link) if text(link, "access") != Some("full-access") => {
                ProjectCommands::RequestNotPermitted
            }
            _ => ProjectCommands::Permitted,
        }
    }

    fn project_commands_for_agent(
        &self,
        link_origin: Option<&Value>,
        modes: &DispatchModesImpl,
        max_runtime_mode: Option<RuntimeMode>,
    ) -> ProjectCommands {
        let link = self.project_commands_for_link(link_origin);
        let full_access = modes.runtime_mode == RuntimeMode::FullAccess
            && max_runtime_mode.is_none_or(|limit| limit == RuntimeMode::FullAccess)
            && modes.interaction_mode == ProviderInteractionMode::Default;
        match link {
            ProjectCommands::Permitted if !full_access => ProjectCommands::AgentBelowFullAccess,
            link => link,
        }
    }
}

struct FakeProjects;

impl LaunchProjects for FakeProjects {
    fn get_by_id<'a>(&'a self, project_id: &'a str) -> Answer<'a, Option<LaunchProject>> {
        let (title, root) = match project_id {
            PROJECT => ("Project", ROOT),
            OTHER_PROJECT => ("Other", "/other-repo"),
            _ => return ok(None),
        };
        ok(Some(LaunchProject {
            id: project_id.to_owned(),
            title: title.to_owned(),
            workspace_root: root.to_owned(),
            scripts: Vec::new(),
        }))
    }
}

struct FakeProviders(Vec<ServerProvider>);

impl LaunchProviders for FakeProviders {
    fn get_providers(&self) -> BoxFuture<'_, Vec<ServerProvider>> {
        now(self.0.clone())
    }
}

/// `ProjectCloneTracker`, whose refusal the test sets.
#[derive(Default)]
pub struct FakeClones(pub Mutex<Option<&'static str>>);

impl LaunchClones for FakeClones {
    fn reject_commands_during_clone(&self, _project_id: &str) -> Result<(), WriteCause> {
        match *self.0.lock().unwrap() {
            Some(refusal) => Err(refusal.into()),
            None => Ok(()),
        }
    }
}

type GetSettings = dyn Fn() -> BoxFuture<'static, Result<ServerSettings, BoxError>> + Send + Sync;

/// The settings that the launch reads, when the test answers other ones than the threads read.
struct LaunchSettings {
    get: Option<Box<GetSettings>>,
    world: Arc<WorldSettings>,
}

impl RunExecutionServerSettings for LaunchSettings {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, BoxError>> {
        match &self.get {
            Some(get) => get(),
            None => self.world.get_settings(),
        }
    }
}

/// The threads of a launch, with the test between it and `dispatch`.
struct InterceptedThreads {
    threads: Arc<ThreadManagementService>,
    intercept: Option<Box<Intercept>>,
}

type Read<'a, T> = BoxFuture<'a, Result<T, OrchestratorError>>;

impl LaunchThreads for InterceptedThreads {
    fn dispatch<'a>(&'a self, command: &'a Value) -> BoxFuture<'a, Dispatched> {
        match &self.intercept {
            Some(intercept) => intercept(command.clone(), Arc::clone(&self.threads)),
            None => LaunchThreads::dispatch(&*self.threads, command),
        }
    }

    fn assert_provider_instance_enabled<'a>(
        &'a self,
        project_id: &'a str,
        command_id: &'a str,
        instance_id: &'a str,
    ) -> BoxFuture<'a, Result<(), ThreadManagementFailure>> {
        let threads: &dyn LaunchThreads = &*self.threads;
        threads.assert_provider_instance_enabled(project_id, command_id, instance_id)
    }

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> Read<'a, ThreadRecords> {
        LaunchThreads::get_thread_records(&*self.threads, thread_id, fields, filter)
    }

    fn get_message_count<'a>(&'a self, thread_id: &'a str) -> Read<'a, i64> {
        LaunchThreads::get_message_count(&*self.threads, thread_id)
    }

    fn get_thread_shell<'a>(&'a self, thread_id: &'a str) -> Read<'a, Option<Value>> {
        LaunchThreads::get_thread_shell(&*self.threads, thread_id)
    }

    fn get_thread_projection<'a>(&'a self, thread_id: &'a str) -> Read<'a, Value> {
        LaunchThreads::get_thread_projection(&*self.threads, thread_id)
    }

    fn get_shell_snapshot<'a>(&'a self, options: &'a ShellRowOptions) -> Read<'a, Value> {
        LaunchThreads::get_shell_snapshot(&*self.threads, options)
    }

    fn get_thread_event_sequence<'a>(&'a self, thread_id: &'a str) -> Read<'a, f64> {
        LaunchThreads::get_thread_event_sequence(&*self.threads, thread_id)
    }

    fn stream_stored_events_from(
        &self,
        input: StreamInput,
    ) -> BoxStream<'static, Result<StreamEvent, OrchestratorError>> {
        LaunchThreads::stream_stored_events_from(&*self.threads, input)
    }
}

/// `HarnessOptions`.
pub struct Options {
    pub git: FakeGit,
    pub managed_folders: FakeManagedFolders,
    pub task_folders: FakeTaskFolders,
    pub run_setup: Box<RunSetup>,
    pub close_terminal: Box<Named<()>>,
    pub generate_branch_name: Box<Generate>,
    /// `serverSettings`, without what has its default.
    pub settings: Value,
    /// `getLaunchSettings`: settings that only the launch reads.
    pub launch_settings: Option<Box<GetSettings>>,
    pub max_runtime_mode: Option<&'static str>,
    pub providers: Vec<ServerProvider>,
    pub output_schemas: Arc<dyn OutputSchemas>,
    /// Stands between the launch and `dispatch`. Pass a command on with [`send`].
    pub dispatch: Option<Box<Intercept>>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            git: FakeGit::default(),
            managed_folders: FakeManagedFolders::default(),
            task_folders: FakeTaskFolders::default(),
            run_setup: Box::new(|_| ok(None)),
            close_terminal: Box::new(|_, _| ok(())),
            generate_branch_name: Box::new(|_| ok("generated-branch".to_owned())),
            settings: json!({}),
            launch_settings: None,
            max_runtime_mode: None,
            providers: Vec::new(),
            output_schemas: Arc::new(WorldOutputSchemas),
            dispatch: None,
        }
    }
}

/// Passes an intercepted command on.
pub fn send(
    command: Value,
    threads: Arc<ThreadManagementService>,
) -> BoxFuture<'static, Dispatched> {
    Box::pin(async move { threads.dispatch(&command).await })
}

pub struct Harness {
    pub launches: Arc<ThreadLaunchService>,
    pub threads: Arc<ThreadManagementService>,
    pub calls: Arc<Calls>,
    pub clones: Arc<FakeClones>,
    pub world: World,
}

impl Harness {
    pub async fn new() -> Self {
        Self::with(Options::default()).await
    }

    pub async fn with(mut options: Options) -> Self {
        let mut settings = options.settings.take();
        // A provider that the settings do not name is off.
        let codex = json!({ "codex": { "driver": "codex", "enabled": true } });
        let settings_map = settings.as_object_mut().unwrap();
        settings_map.entry("providerInstances").or_insert(codex);
        let world = World::with(WorldOptions {
            max_runtime_mode: options.max_runtime_mode,
            settings,
            ..WorldOptions::default()
        })
        .await;
        world.project(OTHER_PROJECT).await;
        Self::over(world, options)
    }

    /// The service of the next process, on the database that this one leaves.
    pub fn restarted(self, options: Options) -> Self {
        Self::over(self.world, options)
    }

    fn over(world: World, options: Options) -> Self {
        let threads = Arc::new(over_world(&world, options.output_schemas));
        let calls = Arc::new(Calls::default());
        let clones = Arc::new(FakeClones::default());
        let git = Arc::new(RecordedGit {
            git: options.git,
            calls: Arc::clone(&calls),
        });
        let max_runtime_mode = options.max_runtime_mode.map(|mode| {
            crate::orchestrator::mode_limit::runtime_mode(&json!({ "runtimeMode": mode }))
        });
        let launches = Arc::new(layer(ThreadLaunchServices {
            threads: Arc::new(InterceptedThreads {
                threads: Arc::clone(&threads),
                intercept: options.dispatch,
            }),
            projects: Arc::new(FakeProjects),
            clone_tracker: Arc::clone(&clones) as _,
            setup_tracker: worktree_setup_tracker::layer(),
            terminals: Arc::new(RecordedTerminals {
                close: options.close_terminal,
                calls: Arc::clone(&calls),
            }),
            git: Arc::clone(&git) as _,
            checkpoint_store: git,
            setup_scripts: Arc::new(RecordedSetups {
                run: options.run_setup,
                calls: Arc::clone(&calls),
            }),
            provider_registry: Arc::new(FakeProviders(options.providers)),
            server_settings: Arc::new(LaunchSettings {
                get: options.launch_settings,
                world: Arc::clone(&world.settings),
            }),
            max_runtime_mode,
            text_generation: Arc::new(RecordedNames {
                generate: options.generate_branch_name,
                calls: Arc::clone(&calls),
            }),
            receipts: Arc::new(world.sql.clone()),
            ids: Arc::new(IdAllocatorV2::default()),
            event_sink: Arc::clone(&world.sink),
            managed_folders: Arc::new(options.managed_folders),
            task_folders: Arc::new(options.task_folders),
            clock: Arc::clone(&world.clock) as _,
            is_git_clone_progress_line: |line| line.contains("objects:"),
        }));
        Self {
            launches,
            threads,
            calls,
            clones,
            world,
        }
    }

    /// `launches.launch`, which must not wait for something that never comes.
    pub async fn launch(
        &self,
        input: ThreadLaunchInput,
    ) -> Result<ThreadLaunchResult, ThreadLaunchFailure> {
        self.world.ends(self.launches.launch(input)).await
    }

    /// Waits until every preparation has ended, its clean-up included, and the orchestrator has
    /// reacted. It fails when a fake of the test hangs; use [`Self::turns`] then.
    pub async fn settled(&self) {
        self.world.ends(self.launches.launch.work.settled()).await;
        self.world.settled().await;
    }

    /// Lets every task go on until it waits for the test.
    pub async fn turns(&self) {
        self.world.turns().await;
    }

    /// Moves the clock, and lets what waited for it go on.
    pub async fn advance(&self, millis: i64) {
        self.world.advance(millis);
        self.turns().await;
    }

    pub async fn thread(&self, thread_id: &str) -> Value {
        self.world.thread(thread_id).await
    }

    /// The only run of the thread.
    pub async fn run(&self, thread_id: &str) -> Value {
        let projection = self.world.projection(thread_id).await;
        let runs = list(&projection, "runs");
        assert_eq!(runs.len(), 1, "{runs:?}");
        runs[0].clone()
    }

    /// `prepareRun`'s and `retryPreparation`'s input.
    pub fn preparation(
        &self,
        command_id: &str,
        thread_id: &str,
        run: &Value,
    ) -> ThreadLaunchPreparationInput {
        ThreadLaunchPreparationInput {
            command_id: command_id.to_owned(),
            thread_id: thread_id.to_owned(),
            run_id: text(run, "id").unwrap().to_owned(),
        }
    }

    /// `threads.dispatch` of a command that must be taken.
    pub async fn dispatch(&self, command: &Value) -> OrchestratorV2DispatchResult {
        let dispatched = self.world.ends(self.threads.dispatch(command)).await;
        dispatched.unwrap()
    }

    /// The first stored event of the thread that `is_wanted` takes, those of before included.
    pub async fn stored(&self, thread_id: &str, is_wanted: impl Fn(&Value) -> bool) -> StreamEvent {
        let input = StreamInput {
            thread_id: Some(thread_id.to_owned()),
            ..StreamInput::default()
        };
        let mut events = self.threads.stream_stored_events_from(input);
        let found = async {
            loop {
                let stored = events.next().await.unwrap().unwrap();
                if is_wanted(&stored) {
                    return stored;
                }
            }
        };
        self.world.ends(found).await
    }

    /// `preparationSettled`: once preparation releases the run, or fails it.
    pub async fn preparation_settled(&self, thread_id: &str) -> Value {
        self.stored(thread_id, |stored| {
            let command_id = text(stored, "commandId");
            let released = command_id.is_some_and(|id| id.ends_with(":release"));
            stored["event"]["type"] == "run.updated"
                && (released || stored["event"]["payload"]["status"] == "failed")
        })
        .await;
        self.world.projection(thread_id).await
    }

    /// `updateSettings` that turns the codex instance off for [`PROJECT`].
    pub fn disable_codex(&self) {
        let codex = json!({ "providerInstances": { "codex": { "enabled": false } } });
        let mut settings = self.world.settings.values.lock().unwrap();
        let overrides = json!({ PROJECT: codex });
        settings.insert("projectSettingsOverrides".to_owned(), overrides);
    }

    /// `setupTracker.stream`, up to the first snapshot that `reached` accepts.
    pub async fn setup_reaches(
        &self,
        thread_id: &str,
        reached: impl Fn(&WorktreeSetupSnapshot) -> bool,
    ) -> WorktreeSetupSnapshot {
        let updates = self
            .launches
            .launch
            .services
            .setup_tracker
            .stream(thread_id);
        let updates = updates.filter_map(|update| now(update.filter(&reached)));
        let mut updates = std::pin::pin!(updates);
        self.world.ends(updates.next()).await.unwrap()
    }

    /// `setupTracker.get`.
    pub fn setup(&self, thread_id: &str) -> Option<WorktreeSetupSnapshot> {
        self.launches.launch.services.setup_tracker.get(thread_id)
    }

    /// A stage of the thread's setup card.
    pub fn stage(&self, thread_id: &str, id: WorktreeSetupStageId) -> WorktreeSetupStage {
        let setup = self.setup(thread_id).unwrap();
        let mut stages = setup.stages.into_iter();
        stages.find(|stage| stage.id == id).unwrap()
    }

    /// `setupTracker.cancel`, which returns once the preparation has cleaned up. This waits for the
    /// failure of its run too.
    pub async fn cancel(&self, thread_id: &str) -> bool {
        let tracker = &self.launches.launch.services.setup_tracker;
        let cancelled = self.world.ends(tracker.cancel(thread_id)).await;
        if cancelled {
            self.settled().await;
        }
        cancelled
    }
}

/// `launchInput`: a launch of `thread` in the project folder. A message `text` has the id
/// `<text>:id`.
pub fn input(command: &str, thread: &str, message: Option<&str>) -> ThreadLaunchInput {
    ThreadLaunchInput {
        command_id: command.to_owned(),
        thread_id: Some(thread.to_owned()),
        reuse_existing_thread: false,
        project_id: PROJECT.to_owned(),
        title: "New thread".to_owned(),
        generate_title: false,
        title_renamed: false,
        model_selection: codex(),
        runtime_mode: RuntimeMode::FullAccess,
        interaction_mode: ProviderInteractionMode::Default,
        workspace_strategy: ThreadLaunchWorkspaceStrategy::Root { branch: None },
        agent_profile_id: None,
        initial_message: message.map(|message| ThreadLaunchInitialMessage {
            message_id: Some(format!("{message}:id")),
            text: message.to_owned(),
            ..ThreadLaunchInitialMessage::default()
        }),
        imported_native_thread: None,
        created_by: "user".to_owned(),
        creation_source: "web".to_owned(),
        link_origin: None,
        delegated_from: None,
        workflow_run: None,
    }
}

/// A user's `sendToThread` in [`PROJECT`], without attachments.
pub fn send_input(
    command_id: &str,
    thread_id: &str,
    message_id: &str,
    text: &str,
    mode: ThreadManagementSendMode,
) -> ThreadManagementSendInput {
    ThreadManagementSendInput {
        project_id: PROJECT.to_owned(),
        command_id: command_id.to_owned(),
        thread_id: thread_id.to_owned(),
        message_id: message_id.to_owned(),
        scheduled_task_id: None,
        sender_thread_id: None,
        linked_sender: None,
        text: text.to_owned(),
        attachments: Vec::new(),
        model_selection: None,
        mode,
        fresh_context: false,
        output_schema: None,
        created_by: "user".to_owned(),
        creation_source: "web".to_owned(),
    }
}

/// `{ type: "worktree", baseRef, branch }`.
pub fn worktree(base_ref: &str, branch: Option<&str>) -> ThreadLaunchWorkspaceStrategy {
    ThreadLaunchWorkspaceStrategy::Worktree {
        base_ref: base_ref.to_owned(),
        branch: branch.map(str::to_owned),
        start_from_origin: None,
        repositories: None,
    }
}

/// [`worktree`] with `startFromOrigin: true`.
pub fn worktree_from_origin(base_ref: &str, branch: Option<&str>) -> ThreadLaunchWorkspaceStrategy {
    ThreadLaunchWorkspaceStrategy::Worktree {
        base_ref: base_ref.to_owned(),
        branch: branch.map(str::to_owned),
        start_from_origin: Some(true),
        repositories: None,
    }
}

/// `{ type: "existing_worktree", worktreePath, branch }`.
pub fn existing(worktree_path: &str, branch: Option<&str>) -> ThreadLaunchWorkspaceStrategy {
    ThreadLaunchWorkspaceStrategy::ExistingWorktree {
        worktree_path: worktree_path.to_owned(),
        branch: branch.map(str::to_owned),
    }
}
