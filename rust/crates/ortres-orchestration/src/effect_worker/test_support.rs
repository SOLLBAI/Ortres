//! Fakes that the tests of the effects, the restart continuation and the recovery share.

use std::sync::Mutex;

use futures::future::BoxFuture;
use ortres_shared::server_settings::ServerSettings;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};

use super::inputs::{EffectThreads, ThreadCallError};
use crate::provider_commit_batch::BoxError;
use crate::run_execution_service::RunExecutionServerSettings;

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

    pub(crate) fn command_types(&self) -> Vec<String> {
        let commands = self.commands();
        let types = commands.iter().map(|command| command["type"].as_str());
        types.map(|kind| kind.unwrap().to_owned()).collect()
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
