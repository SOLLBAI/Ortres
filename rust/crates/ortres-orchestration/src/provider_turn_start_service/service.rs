//! `ProviderTurnStartServiceV2`: one start under the thread's workspace lease, and the settlement
//! of a run whose starts are spent.

use futures::future::BoxFuture;
use ortres_provider::provider_failure_text::ProviderFailureInput;
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::thread_records::ProjectionRecordFilter;

use super::deliver::{
    SettleRunBeforeStart, Starting, StartingRun, Workspace, error_item, provider_failure,
    settle_run_before_start,
};
use super::inputs::{ProviderTurnStartServices, RecreatedWorktree};
use super::legacy_input_run_ids::Loading;
use super::{
    FailStartingRunError, FailStartingRunInput, ProviderTurnStartError, ProviderTurnStartExit,
    ProviderTurnStartInput, ProviderTurnStartRunStateMissingError, ProviderTurnStartServiceV2Shape,
    START_GAVE_UP_MESSAGE, Stop,
};
use crate::orchestrator::closure::required;
use crate::orchestrator::helpers::{find, text};
use crate::run_execution_service::{RunExecutionCause, RunExecutionServiceV2StartRootRunInput};

pub struct ProviderTurnStartServiceV2 {
    services: ProviderTurnStartServices,
}

/// The service with what it needs.
pub fn layer(services: ProviderTurnStartServices) -> ProviderTurnStartServiceV2 {
    ProviderTurnStartServiceV2 { services }
}

/// What is left to do once startup gives up the workspace.
enum Started {
    /// The run was settled, or something else took it over.
    Done,
    WorktreeSetup(Box<Starting>, RecreatedWorktree),
    ProviderTurn(Box<RunExecutionServiceV2StartRootRunInput>),
}

impl ProviderTurnStartServiceV2 {
    /// `start`: everything that must happen while no one else may change the workspace. Every
    /// write until `running` is conditional, so stopping between two steps leaves the run
    /// `starting`, for the next attempt or for restart recovery.
    async fn start_up(
        &self,
        input: &ProviderTurnStartInput,
        starting_run: &mut Option<StartingRun>,
    ) -> Result<Started, Stop> {
        let Some(starting) = Starting::load(&self.services, input, starting_run).await? else {
            return Ok(Started::Done);
        };
        if !starting.retire_side_chat_handoffs().await? || starting.settle_without_turn().await? {
            return Ok(Started::Done);
        }
        match starting.restore_workspace().await? {
            Workspace::Ready => {}
            Workspace::Settled => return Ok(Started::Done),
            Workspace::NeedsSetup(recreated) => {
                return Ok(Started::WorktreeSetup(Box::new(starting), recreated));
            }
        }
        let Some(opened) = starting.open().await? else {
            return Ok(Started::Done);
        };
        let mut loading = Loading::new(starting, opened).await?;
        let Some(provider_thread) = loading.load_provider_thread().await? else {
            return Ok(Started::Done);
        };
        Ok(match loading.begin(provider_thread).await? {
            Some(turn) => Started::ProviderTurn(Box::new(turn)),
            None => Started::Done,
        })
    }

    /// Startup under the leases of its folder. Storage cleanup removes worktrees under the same
    /// lease. Only startup holds it; the provider turn runs after it is released.
    async fn start_up_in_workspace(
        &self,
        input: &ProviderTurnStartInput,
        starting_run: &mut Option<StartingRun>,
    ) -> Result<Started, Stop> {
        let filter = ProjectionRecordFilter::default();
        let records = self
            .services
            .records
            .get_thread_records(&input.thread_id, &[], filter);
        let thread = records.await?.thread;
        let worktree_path = text(&thread, "worktreePath");
        let cwd = match worktree_path {
            Some(worktree_path) => Some(worktree_path.to_owned()),
            None => {
                let project_id = required(&thread, "projectId");
                self.services
                    .projects
                    .get_workspace_root(project_id)
                    .await?
            }
        };
        let Some(cwd) = cwd else {
            return self.start_up(input, starting_run).await;
        };
        let mut started = None;
        let start_up: BoxFuture<'_, ()> = Box::pin(async {
            started = Some(self.start_up(input, starting_run).await);
        });
        let leases = &self.services.leases;
        let start_up = match worktree_path {
            Some(worktree_path) => leases.with_workspace_lease(worktree_path, start_up),
            None => start_up,
        };
        leases.with_turn_start_reservation(&cwd, start_up).await;
        started.unwrap_or(Err(Stop::Interrupted))
    }

    async fn start_and_run(
        &self,
        input: &ProviderTurnStartInput,
        starting_run: &mut Option<StartingRun>,
    ) -> Result<(), Stop> {
        match self.start_up_in_workspace(input, starting_run).await? {
            Started::Done => Ok(()),
            Started::WorktreeSetup(starting, recreated) => {
                if !starting.set_up_worktree(recreated).await? {
                    return Ok(());
                }
                match self.start_with_workspace_lease(input.clone()).await {
                    Ok(()) => Ok(()),
                    Err(ProviderTurnStartExit::Interrupted) => Err(Stop::Interrupted),
                    Err(ProviderTurnStartExit::Failed(error)) => Err(error.into()),
                }
            }
            Started::ProviderTurn(turn) => {
                // Run execution owns finalization after the running write. A later failure must
                // not settle a replacement attempt committed by steering.
                if let Err(error) = self.services.run_execution.start_root_run(*turn).await {
                    tracing::warn!(
                        run_id = input.run_id,
                        %error,
                        "Run execution failed after starting"
                    );
                }
                Ok(())
            }
        }
    }

    fn start_with_workspace_lease(
        &self,
        input: ProviderTurnStartInput,
    ) -> BoxFuture<'_, Result<(), ProviderTurnStartExit>> {
        Box::pin(async move {
            let mut starting_run = None;
            let started = self.start_and_run(&input, &mut starting_run).await;
            started.map_err(|stop| match stop {
                Stop::Interrupted => ProviderTurnStartExit::Interrupted,
                Stop::Failed(cause) => {
                    let (attempt_id, root_node_id) = match starting_run {
                        Some(StartingRun {
                            attempt_id: Some(attempt_id),
                            root_node_id: Some(root_node_id),
                        }) => (Some(attempt_id), Some(root_node_id)),
                        _ => (None, None),
                    };
                    ProviderTurnStartExit::Failed(ProviderTurnStartError {
                        run_id: input.run_id,
                        cause: Some(cause),
                        attempt_id,
                        root_node_id,
                    })
                }
            })
        })
    }

    async fn settle_starting_run(&self, input: &FailStartingRunInput) -> Result<bool, Stop> {
        let FailStartingRunInput {
            thread_id,
            run_id,
            attempt_id,
            root_node_id,
        } = input;
        let context = self
            .services
            .projections
            .get_turn_start_context(thread_id, run_id)
            .await?;
        let records = &context.records;
        let run = find(&records.runs, Some(run_id)).filter(|run| {
            text(run, "status") == Some("starting")
                && text(run, "activeAttemptId") == Some(attempt_id)
                && text(run, "rootNodeId") == Some(root_node_id)
        });
        let Some(run) = run else {
            return Ok(true);
        };
        let (Some(root_node), Some(attempt)) = (
            find(&records.nodes, Some(root_node_id)),
            find(&records.attempts, Some(attempt_id)),
        ) else {
            return Ok(false);
        };
        let failure = provider_failure(&ProviderFailureInput {
            message: Some(START_GAVE_UP_MESSAGE),
            ..ProviderFailureInput::default()
        });
        let settle = SettleRunBeforeStart {
            run,
            root_node,
            attempt,
            turn_items: &records.turn_items,
            signal: "provider-turn-start-failure",
            status: "failed",
            now: &format_iso_millis((self.services.now)()),
            started: false,
            provider_instance_id: &run["providerInstanceId"],
            item_provider_thread_id: &run["providerThreadId"],
            item: error_item("Turn failed to start", failure),
            provider_thread_update: None,
        };
        settle_run_before_start(&self.services, settle).await?;
        Ok(true)
    }
}

impl ProviderTurnStartServiceV2Shape for ProviderTurnStartServiceV2 {
    fn start(
        &self,
        input: ProviderTurnStartInput,
    ) -> BoxFuture<'_, Result<(), ProviderTurnStartExit>> {
        self.start_with_workspace_lease(input)
    }

    fn fail_starting_run(
        &self,
        input: FailStartingRunInput,
    ) -> BoxFuture<'_, Result<(), FailStartingRunError>> {
        Box::pin(async move {
            let settled = self.settle_starting_run(&input).await;
            let run_id = input.run_id;
            match settled {
                Ok(true) => Ok(()),
                Ok(false) => Err(FailStartingRunError::RunStateMissing(
                    ProviderTurnStartRunStateMissingError { run_id },
                )),
                Err(stop) => Err(FailStartingRunError::Start(ProviderTurnStartError {
                    run_id,
                    cause: Some(match stop {
                        Stop::Failed(cause) => cause,
                        Stop::Interrupted => RunExecutionCause::from(
                            ortres_provider::provider_adapter_error::ProviderAdapterV2Error::Interrupted,
                        ),
                    }),
                    ..ProviderTurnStartError::default()
                })),
            }
        })
    }
}
