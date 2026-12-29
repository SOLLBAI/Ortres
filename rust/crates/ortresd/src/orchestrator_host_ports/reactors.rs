//! Starts the services that act on threads without a request.
//!
//! Node starts the same ones for the threads it runs (`threadReactors.ts`). Two of any one would
//! compact, wake, settle or resume the same thread, so only what runs the threads starts these.

use std::sync::Arc;

use futures::StreamExt as _;
use ortres_orchestration::delegated_task_question_reactor::{
    DelegatedTaskQuestionReactor, DelegatedTaskQuestionServices,
};
use ortres_orchestration::idle_compaction::{IdleCompactionService, IdleCompactionServices};
use ortres_orchestration::provider_commit_batch::BoxError;
use ortres_orchestration::pull_request_sync_reactor::{
    BackgroundOrchestrator, PullRequestSyncReactor, PullRequestSyncServices, RandomUuid,
};
use ortres_orchestration::pull_request_watch_reactor::{
    PullRequestWatchReactor, PullRequestWatchServices,
};
use ortres_orchestration::runtime_layer::OrchestrationRuntime;
use ortres_orchestration::thread_settlement_service::{
    HostSettlementFiles, SettlementServerSettings as _, ThreadSettlementServiceV2,
    ThreadSettlementServices,
};
use ortres_orchestration::usage_limit_recovery_worker::UsageLimitRecoveryWorker;
use ortres_orchestration::worktree_branch_sync::WorktreeBranchSync;
use ortres_provider::provider_core::server_random_uuid::random_uuid_v4;
use serde_json::Value;
use tokio::task::JoinSet;

use super::background::{
    BranchStatuses, FollowedSettings, ProjectSettleScripts, ProjectShells, SharedWorktrees,
    ThreadTerminals, branch_changes,
};
use crate::project::project_service::ProjectService;
use crate::project::project_setup_script_runner::ProjectSetupScriptRunner;
use crate::pull_request::pull_request_service::live::PullRequestLive;
use crate::pull_request::pull_request_service::live::background::BackgroundPullRequests;
use crate::scheduling::scheduler;
use crate::source_control::source_control_services::SourceControlServices;
use crate::source_control::thread_pull_requests::Hosts;
use crate::vcs_branch::VcsState;

#[derive(Clone)]
pub struct ReactorInputs {
    pub vcs: Arc<VcsState>,
    pub source_control: Arc<SourceControlServices>,
    pub pull_requests: Arc<PullRequestLive>,
    /// Both of `WorkspacePorts`.
    pub projects: Arc<ProjectService>,
    pub setup_script_runner: Arc<ProjectSetupScriptRunner>,
    /// The Git executable.
    pub git: String,
}

/// Dropping it ends them all.
pub struct RunningReactors {
    _compaction: IdleCompactionService,
    _questions: DelegatedTaskQuestionReactor,
    _watches: PullRequestWatchReactor,
    syncs: PullRequestSyncReactor,
    _settlement: ThreadSettlementServiceV2,
    _limit_recovery: Box<dyn Send>,
    _loops: JoinSet<()>,
}

impl RunningReactors {
    /// `PullRequestSyncReactor.requestSync` of a `ThreadPullRequestKey`.
    pub fn sync_pull_request(&self, key: &Value) {
        self.syncs.request_sync(key);
    }
}

/// Call it inside a tokio runtime, after `OrchestrationRuntime::start`. It asks Node for the
/// settings, so it fails while Node cannot answer.
pub async fn start(
    runtime: &OrchestrationRuntime,
    inputs: ReactorInputs,
) -> Result<RunningReactors, BoxError> {
    let stores = &runtime.stores;
    let (sql, clock) = (Arc::new(stores.sql.clone()), &stores.clock);
    let threads = runtime.threads.management();
    let orchestrator: Arc<dyn BackgroundOrchestrator> = runtime.orchestrator.clone();
    let node = Arc::clone(inputs.vcs.node());
    let settings = Arc::new(FollowedSettings(Arc::clone(&node)));
    let git = Arc::new(BranchStatuses(inputs.vcs));
    let pull_requests = Arc::new(BackgroundPullRequests(inputs.pull_requests));
    let source_control = Arc::new(Hosts(Arc::clone(&inputs.source_control.definitions)));
    let random_uuid: RandomUuid = Arc::new(random_uuid_v4);

    let compaction = IdleCompactionService::new(IdleCompactionServices {
        orchestrator: Arc::clone(&orchestrator),
        projections: sql.clone(),
        settings: settings.clone(),
        clock: Arc::clone(clock),
        activation: None,
    });
    let questions = DelegatedTaskQuestionReactor::new(DelegatedTaskQuestionServices {
        orchestrator: Arc::clone(&orchestrator),
        projections: sql.clone(),
        activation: None,
    });
    let watches = PullRequestWatchReactor::new(PullRequestWatchServices {
        orchestrator: Arc::clone(&orchestrator),
        projections: sql.clone(),
        pull_requests: pull_requests.clone(),
        source_control: source_control.clone(),
        random_uuid: Arc::clone(&random_uuid),
        clock: Arc::clone(clock),
        activation: None,
    });
    let syncs = PullRequestSyncReactor::new(PullRequestSyncServices {
        orchestrator: Arc::clone(&orchestrator),
        projections: sql.clone(),
        pull_requests: pull_requests.clone(),
        git: git.clone(),
        source_control: source_control.clone(),
        random_uuid: Arc::clone(&random_uuid),
        clock: Arc::clone(clock),
        activation: None,
    })
    .map_err(|error| Arc::new(error) as BoxError)?;
    let settlement = ThreadSettlementServiceV2::new(ThreadSettlementServices {
        orchestrator,
        projections: sql.clone(),
        projects: Arc::new(ProjectShells(inputs.projects)),
        settings: settings.clone(),
        git,
        pull_requests,
        terminals: Arc::new(ThreadTerminals),
        scripts: Arc::new(ProjectSettleScripts(inputs.setup_script_runner)),
        files: Arc::new(HostSettlementFiles),
        source_control,
        random_uuid,
        clock: Arc::clone(clock),
        activation: None,
    });
    settlement.start().await?;
    compaction.start();
    questions.start();
    watches.start();
    syncs.start();

    let mut loops = JoinSet::new();
    let recovery_clock = Arc::clone(clock);
    let recovery = Arc::new(UsageLimitRecoveryWorker::new(
        sql.clone(),
        threads.clone(),
        runtime.orchestrator.clone(),
        settings.clone(),
        Arc::new(move || recovery_clock.now()),
    ));
    let events = runtime.orchestrator.clone();
    let listening = Arc::clone(&recovery);
    let changes = settings.subscribe_changes().map(|_| ()).boxed();
    loops.spawn(async move {
        let events = events.stream_domain_events();
        listening.listen(events, changes).await;
    });
    let scheduler = scheduler::make(None).await;
    let sweeps = scheduler.register("usage-limit-recovery", move || {
        let recovery = Arc::clone(&recovery);
        async move { recovery.sweep().await }
    });
    let limit_recovery = Box::new(sweeps.await);

    let branches = Arc::new(WorktreeBranchSync {
        inputs: Arc::new(SharedWorktrees {
            sql: stores.sql.clone(),
            orchestrator: runtime.orchestrator.clone(),
            git: inputs.git,
        }),
        threads,
    });
    loops.spawn(branches.run(branch_changes(&node)));

    Ok(RunningReactors {
        _compaction: compaction,
        _questions: questions,
        _watches: watches,
        syncs,
        _settlement: settlement,
        _limit_recovery: limit_recovery,
        _loops: loops,
    })
}
