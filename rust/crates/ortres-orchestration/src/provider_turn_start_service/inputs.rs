//! What the service takes in.

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_provider::provider_options::ModelSelection;
use ortres_shared::server_settings::ServerSettings;
pub use ortres_store::control_reads::turn_start::TurnStartContext;
use ortres_store::control_reads::{
    ControlReadError, ProjectionStoreV2Error, ReadCause, runtime_recovery, single_records,
    turn_start,
};
use ortres_store::run_checks;
use ortres_store::thread_records::records::{self, ThreadRecords};
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::Value;

use crate::context_handoff_service::{
    self, ContextHandoffServiceV2, ProjectionStoreError, ThreadRecordField, ThreadRecordStore,
};
use crate::provider_session_manager::ProviderSessionManagerV2Shape;
use crate::provider_turn_control_service::ProjectComposerContextForProvider;
use crate::run_execution_service::{
    RunBaseline, RunBaselineInput, RunExecutionCause, RunExecutionEventSink,
    RunExecutionServerSettings, RunExecutionServiceV2, RunExecutionServiceV2Error,
    RunExecutionServiceV2StartRootRunInput,
};
use crate::runtime_policy::RuntimePolicyV2;
use crate::sql_client::{Clock, SqlClient};
use crate::turn_item_position_store::{
    self, TurnItemPositionStoreError, TurnItemPositionStoreV2Shape,
};

type Read<'a, T> = BoxFuture<'a, Result<T, ProjectionStoreV2Error>>;

/// The reads of `ProjectionStoreV2` that only a turn start makes.
pub trait ProviderTurnStartProjections: Send + Sync {
    fn get_turn_start_context<'a>(
        &'a self,
        thread_id: &'a str,
        run_id: &'a str,
    ) -> Read<'a, TurnStartContext>;

    /// The thread's turn items, or those of `run_ids` only.
    fn get_turn_start_history<'a>(
        &'a self,
        thread_id: &'a str,
        run_ids: Option<Vec<String>>,
    ) -> Read<'a, Vec<Value>>;

    fn get_runtime_recovery_projection<'a>(&'a self, thread_id: &'a str)
    -> Read<'a, ThreadRecords>;
}

impl ProviderTurnStartProjections for SqlClient {
    fn get_turn_start_context<'a>(
        &'a self,
        thread_id: &'a str,
        run_id: &'a str,
    ) -> Read<'a, TurnStartContext> {
        Box::pin(async move {
            let context = self.read(|connection| {
                turn_start::get_turn_start_context(connection, thread_id, run_id)
            });
            Ok(context.await?)
        })
    }

    fn get_turn_start_history<'a>(
        &'a self,
        thread_id: &'a str,
        run_ids: Option<Vec<String>>,
    ) -> Read<'a, Vec<Value>> {
        Box::pin(async move {
            let history = self.read(|connection| {
                turn_start::get_turn_start_history(connection, thread_id, run_ids.as_deref())
            });
            Ok(history.await?)
        })
    }

    fn get_runtime_recovery_projection<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> Read<'a, ThreadRecords> {
        Box::pin(async move {
            let projection = self.read(|connection| {
                runtime_recovery::get_runtime_recovery_projection(connection, thread_id)
            });
            Ok(projection.await?)
        })
    }
}

/// The other reads of `ProjectionStoreV2` this service needs.
pub trait ProviderTurnStartRecords: Send + Sync {
    fn get_run<'a>(&'a self, thread_id: &'a str, run_id: &'a str) -> Read<'a, Option<Value>>;

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> Read<'a, ThreadRecords>;

    fn has_unpaired_run_interrupt_request<'a>(
        &'a self,
        thread_id: &'a str,
        request_id: &'a str,
        result_id: &'a str,
    ) -> Read<'a, bool>;
}

impl ProviderTurnStartRecords for SqlClient {
    fn get_run<'a>(&'a self, thread_id: &'a str, run_id: &'a str) -> Read<'a, Option<Value>> {
        Box::pin(async move {
            let run =
                self.read(|connection| single_records::get_run(connection, thread_id, run_id));
            Ok(run.await?)
        })
    }

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> Read<'a, ThreadRecords> {
        Box::pin(async move {
            let records = self.read(|connection| {
                records::get_thread_records(connection, thread_id, fields, &filter)
            });
            Ok(records.await?)
        })
    }

    fn has_unpaired_run_interrupt_request<'a>(
        &'a self,
        thread_id: &'a str,
        request_id: &'a str,
        result_id: &'a str,
    ) -> Read<'a, bool> {
        Box::pin(async move {
            let unpaired = self.read(|connection| {
                run_checks::has_unpaired_run_interrupt_request(
                    connection, thread_id, request_id, result_id,
                )
            });
            let unreadable = || ControlReadError::read(thread_id, ReadCause::Deferred);
            Ok(unpaired.await.ok_or_else(unreadable)?)
        })
    }
}

/// The records as the history readers of `ContextHandoffService.ts` ask for them.
pub(super) struct HandoffRecords<'a>(pub(super) &'a dyn ProviderTurnStartRecords);

impl ThreadRecordStore for HandoffRecords<'_> {
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ThreadRecordField],
        turn_item_run_ids: Option<Vec<Option<String>>>,
    ) -> BoxFuture<'a, Result<context_handoff_service::ThreadRecords, ProjectionStoreError>> {
        Box::pin(async move {
            let fields: Vec<ProjectionRecordField> = (fields.iter())
                .map(|field| match field {
                    ThreadRecordField::Runs => ProjectionRecordField::Runs,
                    ThreadRecordField::Attempts => ProjectionRecordField::Attempts,
                    ThreadRecordField::TurnItems => ProjectionRecordField::TurnItems,
                })
                .collect();
            let filter = ProjectionRecordFilter {
                turn_item_run_ids,
                ..ProjectionRecordFilter::default()
            };
            let records =
                (self.0.get_thread_records(thread_id, &fields, filter).await).map_err(|cause| {
                    match cause {
                        ProjectionStoreV2Error::ThreadNotFound(missing) => {
                            ProjectionStoreError::ThreadNotFound {
                                thread_id: missing.thread_id,
                            }
                        }
                        cause => ProjectionStoreError::Other {
                            cause: cause.to_string(),
                        },
                    }
                })?;
            Ok(context_handoff_service::ThreadRecords {
                thread: records.thread,
                runs: records.runs,
                attempts: records.attempts,
                turn_items: records.turn_items,
            })
        })
    }
}

/// `TurnItemPositionStoreV2.allocate` with `placement: "run_start"`.
pub trait ProviderTurnStartPositions: Send + Sync {
    fn allocate_at_run_start<'a>(
        &'a self,
        thread_id: &'a str,
        turn_item_id: &'a str,
        run_id: &'a str,
        run_ordinal: i64,
    ) -> BoxFuture<'a, Result<i64, TurnItemPositionStoreError>>;
}

/// The store writes to the bare connection, so it needs a transaction of its own.
impl ProviderTurnStartPositions for SqlClient {
    fn allocate_at_run_start<'a>(
        &'a self,
        thread_id: &'a str,
        turn_item_id: &'a str,
        run_id: &'a str,
        run_ordinal: i64,
    ) -> BoxFuture<'a, Result<i64, TurnItemPositionStoreError>> {
        Box::pin(async move {
            let positions = turn_item_position_store::layer(self.connection());
            let allocate = async {
                Ok(positions.allocate(
                    thread_id,
                    turn_item_id,
                    Some(run_id),
                    Some(run_ordinal),
                    Some("run_start"),
                    false,
                ))
            };
            let allocated: rusqlite::Result<_> = self.with_transaction(allocate).await;
            allocated.unwrap_or_else(|error| {
                Err(TurnItemPositionStoreError {
                    thread_id: thread_id.to_owned(),
                    turn_item_id: turn_item_id.to_owned(),
                    cause: Some(error.to_string()),
                })
            })
        })
    }
}

/// `RunExecutionServiceV2`, the members a turn start uses.
pub trait ProviderTurnStartRunExecution: Send + Sync {
    fn fork_baseline(&self, input: RunBaselineInput) -> RunBaseline;

    fn start_root_run(
        &self,
        input: RunExecutionServiceV2StartRootRunInput,
    ) -> BoxFuture<'_, Result<(), RunExecutionServiceV2Error>>;
}

impl ProviderTurnStartRunExecution for RunExecutionServiceV2 {
    fn fork_baseline(&self, input: RunBaselineInput) -> RunBaseline {
        Self::fork_baseline(self, input)
    }

    fn start_root_run(
        &self,
        input: RunExecutionServiceV2StartRootRunInput,
    ) -> BoxFuture<'_, Result<(), RunExecutionServiceV2Error>> {
        Box::pin(Self::start_root_run(self, input))
    }
}

/// `workspaceLease.ts`. Paths come as stored: resolve them as `path.resolve` does. The answer polls
/// `startup` only while it holds what it took, and gives that up when it ends or is dropped.
pub trait ProviderTurnStartLeases: Send + Sync {
    /// `withTurnStartReservation`: waits out checkpoint restores in an overlapping folder.
    fn with_turn_start_reservation<'a>(
        &'a self,
        cwd: &'a str,
        startup: BoxFuture<'a, ()>,
    ) -> BoxFuture<'a, ()>;

    /// `withWorkspaceLease`
    fn with_workspace_lease<'a>(
        &'a self,
        worktree_path: &'a str,
        startup: BoxFuture<'a, ()>,
    ) -> BoxFuture<'a, ()>;
}

/// `ProjectService`
pub trait ProviderTurnStartProjects: Send + Sync {
    /// The `workspaceRoot` of `getById(projectId, { includeDeleted: true })`.
    fn get_workspace_root<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, RunExecutionCause>>;
}

/// A worktree that was missing, and the project it belongs to.
#[derive(Debug, Clone, PartialEq)]
pub struct RecreatedWorktree {
    /// The project's contract JSON.
    pub project: Value,
    pub worktree_path: String,
}

/// `restoreMissingWorktree.ts`
pub trait ProviderTurnStartWorktrees: Send + Sync {
    /// `restoreMissingWorktree`, for a caller that holds the workspace lease. An error has a
    /// `message` to show.
    fn restore_missing_worktree<'a>(
        &'a self,
        thread: &'a Value,
    ) -> BoxFuture<'a, Result<Option<RecreatedWorktree>, RunExecutionCause>>;

    /// `ThreadWorktreeRestore.takeRecreated`
    fn take_recreated(&self, thread_id: &str) -> Option<RecreatedWorktree>;
}

/// The input of `ProjectSetupScriptRunner.runForThread`, with `observeCompletion` set.
#[derive(Debug, Clone, PartialEq)]
pub struct SetupScriptInput {
    pub thread_id: String,
    pub project_id: String,
    pub project_cwd: String,
    pub worktree_path: String,
    /// The project's contract JSON.
    pub project: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SetupScriptCompletion {
    /// `None` when the terminal closed before the script ended.
    pub exit_code: Option<i64>,
}

pub struct StartedSetupScript {
    pub r#async: bool,
    pub completion: BoxFuture<'static, SetupScriptCompletion>,
}

/// `ProjectSetupScriptRunner`
pub trait ProviderTurnStartSetupScripts: Send + Sync {
    /// `None` when no script started, or its end cannot be observed.
    fn run_for_thread(
        &self,
        input: SetupScriptInput,
    ) -> BoxFuture<'_, Result<Option<StartedSetupScript>, RunExecutionCause>>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TryHandlePromptCommandInput {
    pub instance_id: String,
    pub text: String,
    pub has_attachments: bool,
    pub sent_by_person: bool,
}

/// `ProviderAuthService`
pub trait ProviderTurnStartAuth: Send + Sync {
    /// Whether the text was an account command, which is done then. Fails with
    /// `ProviderSetupError.detail`.
    fn try_handle_prompt_command(
        &self,
        input: TryHandlePromptCommandInput,
    ) -> BoxFuture<'_, Result<bool, String>>;
}

/// `ProviderRegistry`
pub trait ProviderTurnStartProviders: Send + Sync {
    /// The `ServerProvider`s.
    fn get_providers(&self) -> BoxFuture<'_, Vec<Value>>;
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServedContextWindow {
    pub window: Option<u64>,
    /// The linked server that does not list the model.
    pub unmatched: Option<String>,
}

/// `InferenceServerRegistry.ts`
pub trait ProviderTurnStartInferenceServers: Send + Sync {
    /// `servedContextWindowForModel` with the registry's current snapshots.
    fn served_context_window_for_model<'a>(
        &'a self,
        settings: &'a ServerSettings,
        selection: &'a ModelSelection,
    ) -> BoxFuture<'a, ServedContextWindow>;
}

/// What the layer is built from.
#[derive(Clone)]
pub struct ProviderTurnStartServices {
    pub event_sink: Arc<dyn RunExecutionEventSink>,
    pub context_handoff_service: Arc<dyn ContextHandoffServiceV2>,
    pub leases: Arc<dyn ProviderTurnStartLeases>,
    pub projects: Arc<dyn ProviderTurnStartProjects>,
    pub setup_scripts: Arc<dyn ProviderTurnStartSetupScripts>,
    pub provider_auth: Arc<dyn ProviderTurnStartAuth>,
    pub projections: Arc<dyn ProviderTurnStartProjections>,
    pub records: Arc<dyn ProviderTurnStartRecords>,
    pub provider_sessions: Arc<dyn ProviderSessionManagerV2Shape>,
    pub run_execution: Arc<dyn ProviderTurnStartRunExecution>,
    pub runtime_policy: Arc<dyn RuntimePolicyV2>,
    pub server_settings: Arc<dyn RunExecutionServerSettings>,
    pub inference_servers: Option<Arc<dyn ProviderTurnStartInferenceServers>>,
    /// Without it, a start does not check that the model is still offered.
    pub provider_registry: Option<Arc<dyn ProviderTurnStartProviders>>,
    pub worktrees: Arc<dyn ProviderTurnStartWorktrees>,
    pub turn_item_positions: Arc<dyn ProviderTurnStartPositions>,
    pub project_composer_context_for_provider: ProjectComposerContextForProvider,
    /// `handoffTokenCapConfig`
    pub handoff_token_cap: i64,
    pub now: Clock,
}
