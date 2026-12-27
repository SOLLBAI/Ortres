//! Fakes that the tests of the effects, the restart continuation and the recovery share.

use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use ortres_shared::server_settings::ServerSettings;
use ortres_store::thread_records::records::{ThreadRecords, get_thread_records};
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use super::inputs::{EffectThreads, ThreadCallError};
use super::{EffectExecutionError, EffectExecutor, EffectWorker};
use crate::effect_outbox::sql::SqlEffectOutbox;
use crate::effect_outbox::{OrchestrationEffectRequestV2, OrchestrationEffectV2};
use crate::provider_commit_batch::BoxError;
use crate::restart_continuation::{
    ContinueRestartedRunInput, RestartContinuationServices, continue_restarted_run,
};
use crate::run_execution_service::{RunExecutionCause, RunExecutionServerSettings};
use crate::sql_client::{Clock, SqlClient};

type Read = dyn Fn(
        &str,
        &[ProjectionRecordField],
        &ProjectionRecordFilter,
    ) -> Result<ThreadRecords, ThreadCallError>
    + Send
    + Sync;
type Dispatch = dyn Fn(&Value) -> Result<(), ThreadCallError> + Send + Sync;

/// One call of `recoverDelegatedTask`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Recovered {
    pub(crate) thread_id: String,
    pub(crate) source_run_id: Option<String>,
    pub(crate) completed_run_id: Option<String>,
}

/// `Layer.mock(ThreadManagementService)`: keeps what it was told.
pub(crate) struct FakeThreads {
    read: Box<Read>,
    answer: Box<Dispatch>,
    commands: Mutex<Vec<Value>>,
    recovered: Mutex<Vec<Recovered>>,
}

impl FakeThreads {
    pub(crate) fn reading(
        read: impl Fn(
            &str,
            &[ProjectionRecordField],
            &ProjectionRecordFilter,
        ) -> Result<ThreadRecords, ThreadCallError>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            read: Box::new(read),
            answer: Box::new(|_| Ok(())),
            commands: Mutex::default(),
            recovered: Mutex::default(),
        }
    }

    /// Answers `projection` to every read, whatever it asks for.
    pub(crate) fn of(projection: ThreadRecords) -> Self {
        Self::reading(move |_, _, _| Ok(projection.clone()))
    }

    pub(crate) fn answering(
        mut self,
        answer: impl Fn(&Value) -> Result<(), ThreadCallError> + Send + Sync + 'static,
    ) -> Self {
        self.answer = Box::new(answer);
        self
    }

    /// The dispatched commands, also those that `answering` refused.
    pub(crate) fn commands(&self) -> Vec<Value> {
        self.commands.lock().unwrap().clone()
    }

    pub(crate) fn recovered(&self) -> Vec<Recovered> {
        self.recovered.lock().unwrap().clone()
    }
}

impl EffectThreads for FakeThreads {
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ThreadCallError>> {
        Box::pin(async move { (self.read)(thread_id, fields, &filter) })
    }

    fn dispatch(&self, command: Value) -> BoxFuture<'_, Result<(), ThreadCallError>> {
        Box::pin(async move {
            let answer = (self.answer)(&command);
            self.commands.lock().unwrap().push(command);
            answer
        })
    }

    fn recover_delegated_task<'a>(
        &'a self,
        thread_id: &'a str,
        source_run_id: Option<&'a str>,
        completed_run_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), ThreadCallError>> {
        Box::pin(async move {
            self.recovered.lock().unwrap().push(Recovered {
                thread_id: thread_id.to_owned(),
                source_run_id: source_run_id.map(str::to_owned),
                completed_run_id: completed_run_id.map(str::to_owned),
            });
            Ok(())
        })
    }

    fn stop_delegated_tasks<'a>(
        &'a self,
        _thread_id: &'a str,
        _command_id: &'a str,
        _reason: Option<&'a str>,
    ) -> BoxFuture<'a, Result<(), ThreadCallError>> {
        Box::pin(async { Ok(()) })
    }
}

/// `ServerSettings.layerTest`: only the given keys.
pub(crate) struct FakeSettings(ServerSettings);

impl FakeSettings {
    pub(crate) fn of(settings: Value) -> Self {
        Self(settings.as_object().unwrap().clone())
    }

    pub(crate) fn continuing(enabled: bool) -> Self {
        Self::of(json!({ "continueThreadsAfterServerUpdate": enabled }))
    }
}

impl RunExecutionServerSettings for FakeSettings {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, BoxError>> {
        Box::pin(async { Ok(self.0.clone()) })
    }
}

/// The worker's part in a restart continuation, with settings that allow it. Every other effect
/// just succeeds.
struct Continuations {
    threads: Arc<FakeThreads>,
    now: Clock,
}

impl EffectExecutor for Continuations {
    fn execute(
        &self,
        effect: OrchestrationEffectV2,
        _will_retry: bool,
    ) -> BoxFuture<'_, Result<(), EffectExecutionError>> {
        Box::pin(async move {
            let OrchestrationEffectRequestV2::ProviderRuntimeContinue {
                source_run_id,
                process_loss_count,
                ..
            } = &effect.request
            else {
                return Ok(());
            };
            let settings = FakeSettings::continuing(true);
            let services = RestartContinuationServices {
                threads: self.threads.as_ref(),
                settings: &settings,
                now: &self.now,
            };
            let input = ContinueRestartedRunInput {
                thread_id: &effect.thread_id,
                source_run_id,
                process_loss_count: *process_loss_count,
                cause: None,
            };
            let continued = continue_restarted_run(services, input).await;
            continued.map_err(|error| EffectExecutionError::Retry(format!("{error:?}")))
        })
    }
}

/// Lets a worker do all that waits in the outbox of `sql`. Answers the commands that continue runs,
/// which nobody has dispatched.
pub(crate) async fn worked(sql: SqlClient, outbox: Arc<SqlEffectOutbox>, now: Clock) -> Vec<Value> {
    let threads = Arc::new(FakeThreads::reading(move |thread_id, fields, filter| {
        let connection = sql.connection();
        let connection = connection.lock().unwrap();
        get_thread_records(&connection, thread_id, fields, filter)
            .map_err(|error| ThreadCallError::Failed(RunExecutionCause(json!(error.to_string()))))
    }));
    let executor = Continuations {
        threads: threads.clone(),
        now: now.clone(),
    };
    let worker = EffectWorker::new(outbox, Arc::new(executor), "worker".to_owned(), now);
    worker.drain(100).await.unwrap();
    threads.commands()
}

/// A projection written as the encoded contract JSON; a collection it leaves out is empty.
pub(crate) fn records(projection: &Value) -> ThreadRecords {
    let rows = |key: &str| projection[key].as_array().cloned().unwrap_or_default();
    ThreadRecords {
        thread: projection["thread"].clone(),
        runs: rows("runs"),
        attempts: rows("attempts"),
        nodes: rows("nodes"),
        subagents: rows("subagents"),
        plans: rows("plans"),
        messages: rows("messages"),
        turn_items: rows("turnItems"),
        provider_sessions: rows("providerSessions"),
        provider_threads: rows("providerThreads"),
        provider_turns: rows("providerTurns"),
        runtime_requests: rows("runtimeRequests"),
        checkpoint_scopes: rows("checkpointScopes"),
        checkpoints: rows("checkpoints"),
        context_handoffs: rows("contextHandoffs"),
        context_transfers: rows("contextTransfers"),
    }
}
