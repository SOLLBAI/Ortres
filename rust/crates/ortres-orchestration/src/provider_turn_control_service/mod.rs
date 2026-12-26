#![allow(dead_code)]
// `ProviderAdapterV2Error` is part of the adapter contract and is over the limit.
#![allow(clippy::result_large_err)]

//! Port of `apps/server/src/orchestration-v2/ProviderTurnControlService.ts`: interrupts and steers
//! the turn a provider is running, and passes model and title changes to its live session.
//!
//! Records are encoded contract JSON. Nothing here holds a lock or keeps state, so a dropped call
//! leaves nothing behind.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2InterruptInput, ProviderAdapterV2SteerInput, ProviderAdapterV2TurnMessage,
};
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2ApplyModelSelectionInput, ProviderAdapterV2ApplyThreadTitleInput,
    ProviderAdapterV2SessionRuntime, ProviderAdapterV2StopSubagentInput,
    ProviderAdapterV2SubagentOutcome,
};
use ortres_provider::provider_options::ModelSelection;
use ortres_shared::orchestration_v2_message_sender::with_message_sender_note;
use ortres_store::control_reads::ControlReadError;
use ortres_store::control_reads::contexts::{RunningTurnContext, get_running_turn_context};
use ortres_store::thread_records::records::{
    ProjectionProviderControlContext, ProjectionProviderControlTarget, ThreadRecords,
    get_provider_control_context, get_thread_records,
};
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::event_sink::EventSinkStreamError;
use crate::event_sink::sql_context::SqlEventSink;
use crate::event_sink::stream::{StreamEvent, StreamInput};
use crate::provider_session_manager::{
    ProviderSessionClock, ProviderSessionManagerV2Error, ProviderSessionManagerV2Shape,
};
use crate::run_execution_service::{RunExecutionCause, RunExecutionMcpAppModelContext};
use crate::runtime_request_service::control_read_cause;
use crate::sql_client::SqlClient;

const INTERRUPT_SETTLE_TIMEOUT: Duration = Duration::from_secs(2);
const TERMINAL_READS: u32 = 1_000;

type Read<'a, T> = BoxFuture<'a, Result<T, ControlReadError>>;

/// The reads of `ProjectionStoreV2` this service needs.
pub trait ProviderTurnControlProjections: Send + Sync {
    fn get_provider_control_context<'a>(
        &'a self,
        thread_id: &'a str,
        target: &'a ProjectionProviderControlTarget,
    ) -> Read<'a, ProjectionProviderControlContext>;

    fn get_running_turn_context<'a>(&'a self, thread_id: &'a str) -> Read<'a, RunningTurnContext>;

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: &'a ProjectionRecordFilter,
    ) -> Read<'a, ThreadRecords>;
}

impl ProviderTurnControlProjections for SqlClient {
    fn get_provider_control_context<'a>(
        &'a self,
        thread_id: &'a str,
        target: &'a ProjectionProviderControlTarget,
    ) -> Read<'a, ProjectionProviderControlContext> {
        Box::pin(
            self.read(move |connection| {
                get_provider_control_context(connection, thread_id, target)
            }),
        )
    }

    fn get_running_turn_context<'a>(&'a self, thread_id: &'a str) -> Read<'a, RunningTurnContext> {
        Box::pin(self.read(move |connection| get_running_turn_context(connection, thread_id)))
    }

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: &'a ProjectionRecordFilter,
    ) -> Read<'a, ThreadRecords> {
        Box::pin(
            self.read(move |connection| get_thread_records(connection, thread_id, fields, filter)),
        )
    }
}

/// The reads of `EventSinkV2` this service needs.
pub trait ProviderTurnControlEvents: Send + Sync {
    fn latest_sequence(
        &self,
        thread_id: String,
    ) -> BoxFuture<'_, Result<f64, EventSinkStreamError>>;

    fn stream(
        &self,
        input: StreamInput,
    ) -> BoxStream<'static, Result<StreamEvent, EventSinkStreamError>>;
}

impl ProviderTurnControlEvents for SqlEventSink {
    fn latest_sequence(
        &self,
        thread_id: String,
    ) -> BoxFuture<'_, Result<f64, EventSinkStreamError>> {
        Box::pin(SqlEventSink::latest_sequence(self, Some(thread_id)))
    }

    fn stream(
        &self,
        input: StreamInput,
    ) -> BoxStream<'static, Result<StreamEvent, EventSinkStreamError>> {
        SqlEventSink::stream(self, input)
    }
}

/// `projectComposerContextForProvider` of `packages/shared/src/composerContextReferences.ts`,
/// given a message's text and context records.
pub type ProjectComposerContextForProvider = Arc<dyn Fn(&str, &[Value]) -> String + Send + Sync>;

/// `ProviderTurnControlError["operation"]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderTurnControlOperation {
    Interrupt,
    Restart,
    Steer,
}

impl ProviderTurnControlOperation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Interrupt => "interrupt",
            Self::Restart => "restart",
            Self::Steer => "steer",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderTurnControlError {
    pub thread_id: String,
    pub operation: ProviderTurnControlOperation,
    pub provider_turn_id: String,
    pub turn_completed: Option<bool>,
    pub steer_declined: Option<bool>,
    /// The provider never confirmed the stop; Force stop is the way out.
    pub unresponsive: Option<bool>,
    pub cause: Option<RunExecutionCause>,
}

impl ProviderTurnControlError {
    pub const TAG: &'static str = "ProviderTurnControlError";

    /// This error as the `cause` of another: its fields.
    pub fn to_cause(&self) -> RunExecutionCause {
        let mut fields = json!({
            "_tag": Self::TAG,
            "threadId": self.thread_id,
            "operation": self.operation.as_str(),
            "providerTurnId": self.provider_turn_id,
        });
        for (key, flag) in [
            ("turnCompleted", self.turn_completed),
            ("steerDeclined", self.steer_declined),
            ("unresponsive", self.unresponsive),
        ] {
            if let Some(flag) = flag {
                fields[key] = json!(flag);
            }
        }
        if let Some(cause) = &self.cause {
            fields["cause"] = cause.0.clone();
        }
        RunExecutionCause(fields)
    }
}

impl fmt::Display for ProviderTurnControlError {
    // The TypeScript error declares no message; its cause tells what went wrong.
    fn fmt(&self, _formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        Ok(())
    }
}

impl std::error::Error for ProviderTurnControlError {}

/// What `applyModelSelection` and `applyThreadTitle` fail with.
#[derive(Debug)]
pub enum ProviderTurnApplyError {
    Projection(ControlReadError),
    Session(ProviderSessionManagerV2Error),
    Adapter(ProviderAdapterV2Error),
}

impl fmt::Display for ProviderTurnApplyError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Projection(error) => error.fmt(formatter),
            Self::Session(error) => error.fmt(formatter),
            Self::Adapter(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ProviderTurnApplyError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterruptSubagent {
    pub id: String,
    pub native_task_id: String,
    pub requested_at: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderTurnInterruptInput {
    pub subagent: Option<InterruptSubagent>,
    pub thread_id: String,
    pub provider_session_id: String,
    pub provider_thread_id: String,
    pub provider_turn_id: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProviderTurnSteerInput {
    pub thread_id: String,
    pub provider_session_id: String,
    pub provider_thread_id: String,
    pub provider_turn_id: String,
    pub message_id: String,
    pub model_selection: Option<ModelSelection>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ApplyModelSelectionInput {
    pub thread_id: String,
    pub provider_session_id: String,
    pub provider_thread_id: String,
    pub model_selection: ModelSelection,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyThreadTitleInput {
    pub thread_id: String,
    pub title: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InterruptAndAwaitTerminalInput {
    pub thread_id: String,
    pub provider_session_id: String,
    pub replacement_provider_session_id: Option<String>,
    pub provider_thread_id: String,
    pub provider_turn_id: String,
    pub interrupted_attempt_id: String,
}

type Controlled<'a, T> = BoxFuture<'a, Result<T, ProviderTurnControlError>>;
type Applied<'a> = BoxFuture<'a, Result<(), ProviderTurnApplyError>>;

/// `ProviderTurnControlServiceV2Shape`.
pub trait ProviderTurnControlServiceV2Shape: Send + Sync {
    /// Answers the subagent's outcome when `subagent` names one and the provider knows it.
    fn interrupt(
        &self,
        input: ProviderTurnInterruptInput,
    ) -> Controlled<'_, Option<ProviderAdapterV2SubagentOutcome>>;

    fn steer(&self, input: ProviderTurnSteerInput) -> Controlled<'_, ()>;

    /// Best effort: a turn that ended or moved sessions picks the selection up when it next starts.
    fn apply_model_selection(&self, input: ApplyModelSelectionInput) -> Applied<'_>;

    /// Best effort: a provider thread that is no longer live picks the title up when its next turn
    /// starts.
    fn apply_thread_title(&self, input: ApplyThreadTitleInput) -> Applied<'_>;

    fn interrupt_and_await_terminal(
        &self,
        input: InterruptAndAwaitTerminalInput,
    ) -> Controlled<'_, ()>;
}

/// What the layer is built from.
pub struct ProviderTurnControlServices {
    pub event_sink: Arc<dyn ProviderTurnControlEvents>,
    pub projections: Arc<dyn ProviderTurnControlProjections>,
    pub sessions: Arc<dyn ProviderSessionManagerV2Shape>,
    pub mcp_app_model_context: Arc<dyn RunExecutionMcpAppModelContext>,
    pub project_composer_context_for_provider: ProjectComposerContextForProvider,
    pub clock: Arc<dyn ProviderSessionClock>,
}

/// `ProviderTurnControlServiceV2`.
pub struct ProviderTurnControlServiceV2 {
    services: ProviderTurnControlServices,
}

/// `layer`.
pub fn layer(services: ProviderTurnControlServices) -> ProviderTurnControlServiceV2 {
    ProviderTurnControlServiceV2 { services }
}

/// The call an error is about.
#[derive(Clone, Copy)]
struct Call<'a> {
    thread_id: &'a str,
    operation: ProviderTurnControlOperation,
    provider_turn_id: &'a str,
}

impl Call<'_> {
    fn error(&self, cause: RunExecutionCause) -> ProviderTurnControlError {
        ProviderTurnControlError {
            thread_id: self.thread_id.to_owned(),
            operation: self.operation,
            provider_turn_id: self.provider_turn_id.to_owned(),
            turn_completed: None,
            steer_declined: None,
            unresponsive: None,
            cause: Some(cause),
        }
    }

    fn refused(&self, cause: impl Into<String>) -> ProviderTurnControlError {
        self.error(RunExecutionCause(Value::String(cause.into())))
    }

    fn read(&self) -> impl Fn(ControlReadError) -> ProviderTurnControlError + '_ {
        |error| self.error(control_read_cause(&error))
    }

    fn adapter(&self) -> impl Fn(ProviderAdapterV2Error) -> ProviderTurnControlError + '_ {
        |error| self.error(RunExecutionCause(error.to_cause()))
    }

    fn stream(&self) -> impl Fn(EventSinkStreamError) -> ProviderTurnControlError + '_ {
        |error| {
            let mut cause = serde_json::to_value(&error).unwrap_or_default();
            cause["_tag"] = json!("EventSinkStreamError");
            cause["message"] = json!(error.message());
            self.error(RunExecutionCause(cause))
        }
    }

    fn decode<T: DeserializeOwned>(&self, value: &Value) -> Result<T, ProviderTurnControlError> {
        serde_json::from_value(value.clone()).map_err(|error| self.refused(error.to_string()))
    }
}

struct LoadInput<'a> {
    call: Call<'a>,
    provider_session_id: &'a str,
    replacement_provider_session_id: Option<&'a str>,
    provider_thread_id: &'a str,
    message_id: Option<&'a str>,
}

struct Loaded {
    context: ProjectionProviderControlContext,
    provider_thread: Value,
    provider_turn: Value,
    session: Option<Arc<dyn ProviderAdapterV2SessionRuntime>>,
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

impl ProviderTurnControlServiceV2 {
    async fn session(
        &self,
        call: Call<'_>,
        provider_session_id: &str,
    ) -> Result<Option<Arc<dyn ProviderAdapterV2SessionRuntime>>, ProviderTurnControlError> {
        let session = self.services.sessions.get(provider_session_id).await;
        session.map_err(|error| call.error(error.to_cause()))
    }

    async fn load(&self, input: LoadInput<'_>) -> Result<Loaded, ProviderTurnControlError> {
        use ProviderTurnControlOperation as Operation;

        let call = input.call;
        let target = ProjectionProviderControlTarget {
            provider_thread_id: input.provider_thread_id.to_owned(),
            provider_turn_id: call.provider_turn_id.to_owned(),
            attempt_id: None,
            message_id: input.message_id.map(str::to_owned),
        };
        let context = self
            .services
            .projections
            .get_provider_control_context(call.thread_id, &target)
            .await
            .map_err(call.read())?;
        let invalid = || call.refused("The recorded provider execution target is no longer valid.");
        let (Some(provider_thread), Some(provider_turn)) = (
            context.provider_thread.clone(),
            context.provider_turn.clone(),
        ) else {
            return Err(invalid());
        };
        let recorded = |id: &str| provider_thread["providerSessionId"] == id;
        let targets_recorded_session = recorded(input.provider_session_id);
        let targets_committed_replacement = call.operation == Operation::Restart
            && input.replacement_provider_session_id.is_some_and(recorded);
        if (!targets_recorded_session && !targets_committed_replacement)
            || provider_turn["providerThreadId"] != provider_thread["id"]
        {
            return Err(invalid());
        }
        // A restart-session command commits the replacement binding before its process-bound effect
        // runs. The old live runtime must still receive the interrupt, but only when the projection
        // matches the exact replacement captured by that same durable effect.
        let mut provider_thread = provider_thread;
        if !targets_recorded_session {
            provider_thread["providerSessionId"] = json!(input.provider_session_id);
        }
        let continuing_run = call.operation == Operation::Steer
            && context.run.as_ref().is_some_and(|run| {
                run["status"] == "running"
                    && run["activeAttemptId"] == provider_turn["runAttemptId"]
            });
        if provider_turn["status"] != "running" && !continuing_run {
            if call.operation == Operation::Steer {
                return Err(ProviderTurnControlError {
                    turn_completed: Some(provider_turn["status"] == "completed"),
                    ..call.refused(
                        "The provider turn ended before the steering message was delivered.",
                    )
                });
            }
            return Ok(Loaded {
                context,
                provider_thread,
                provider_turn,
                session: None,
            });
        }
        let session = self.session(call, input.provider_session_id).await?;
        if session.is_none() {
            // Interrupt and restart against an already released session must not fail the durable
            // effect. The turn may still look running until recovery; there is no adapter to stop.
            if call.operation == Operation::Steer {
                return Err(call.refused(format!(
                    "Provider session {} is not active.",
                    input.provider_session_id
                )));
            }
            tracing::warn!(
                thread_id = call.thread_id,
                operation = call.operation.as_str(),
                provider_session_id = input.provider_session_id,
                provider_turn_id = call.provider_turn_id,
                provider_turn_status = provider_turn["status"].as_str(),
                "Provider interrupt/restart found no live session; treating as already stopped"
            );
        }
        Ok(Loaded {
            context,
            provider_thread,
            provider_turn,
            session,
        })
    }

    async fn is_settled(
        &self,
        call: Call<'_>,
        target: &ProjectionProviderControlTarget,
    ) -> Result<bool, ProviderTurnControlError> {
        let context = self
            .services
            .projections
            .get_provider_control_context(call.thread_id, target)
            .await
            .map_err(call.read())?;
        let running = |record: &Option<Value>| {
            (record.as_ref()).is_some_and(|record| record["status"] == "running")
        };
        Ok(!running(&context.provider_turn) && !running(&context.attempt))
    }

    async fn await_settled(
        &self,
        call: Call<'_>,
        target: ProjectionProviderControlTarget,
    ) -> Result<(), ProviderTurnControlError> {
        let events = &self.services.event_sink;
        let after_sequence = events
            .latest_sequence(call.thread_id.to_owned())
            .await
            .map_err(call.stream())?;
        if self.is_settled(call, &target).await? {
            return Ok(());
        }
        let mut stream = events.stream(StreamInput {
            thread_id: Some(call.thread_id.to_owned()),
            after_sequence: Some(after_sequence),
            event_type: None,
            bounded: false,
        });
        while let Some(event) = stream.next().await {
            let event = event.map_err(call.stream())?;
            let kind = event.pointer("/event/type").and_then(Value::as_str);
            if matches!(kind, Some("provider-turn.updated" | "run-attempt.updated"))
                && self.is_settled(call, &target).await?
            {
                break;
            }
        }
        Ok(())
    }

    async fn run_interrupt(
        &self,
        input: ProviderTurnInterruptInput,
    ) -> Result<Option<ProviderAdapterV2SubagentOutcome>, ProviderTurnControlError> {
        let call = Call {
            thread_id: &input.thread_id,
            operation: ProviderTurnControlOperation::Interrupt,
            provider_turn_id: &input.provider_turn_id,
        };
        let loaded = self
            .load(LoadInput {
                call,
                provider_session_id: &input.provider_session_id,
                replacement_provider_session_id: None,
                provider_thread_id: &input.provider_thread_id,
                message_id: None,
            })
            .await?;
        let session = match loaded.session {
            Some(session) => Some(session),
            None => self.session(call, &input.provider_session_id).await?,
        };
        let Some(session) = session else {
            if input.subagent.is_some() {
                return Err(
                    call.refused("No live provider session can confirm this subagent's outcome.")
                );
            }
            return Ok(None);
        };
        if let Some(subagent) = input.subagent {
            let stop = session.stop_subagent(ProviderAdapterV2StopSubagentInput {
                provider_thread: loaded.provider_thread,
                native_task_id: subagent.native_task_id,
                requested_at: subagent.requested_at,
            });
            let Some(stop) = stop else {
                return Err(
                    call.refused("The provider does not support stopping a native subagent.")
                );
            };
            return stop.await.map_err(call.adapter());
        }
        // Settled turns still reach adapters, which alone know whether background work remains.
        session
            .interrupt_turn(ProviderAdapterV2InterruptInput {
                provider_thread: loaded.provider_thread,
                provider_turn_id: text(&loaded.provider_turn["id"]),
                request_runtime_restart: Some(true),
            })
            .await
            .map_err(|error| {
                let unresponsive = matches!(error, ProviderAdapterV2Error::InterruptTimeout { .. })
                    .then_some(true);
                ProviderTurnControlError {
                    unresponsive,
                    ..call.adapter()(error)
                }
            })?;
        if loaded.provider_turn["status"] == "running" {
            // Let native terminal ingestion finalize the attempt before the Stop follow-up repairs
            // it.
            let target = ProjectionProviderControlTarget {
                provider_thread_id: input.provider_thread_id.clone(),
                provider_turn_id: input.provider_turn_id.clone(),
                attempt_id: loaded.provider_turn["runAttemptId"]
                    .as_str()
                    .map(str::to_owned),
                message_id: None,
            };
            tokio::select! {
                biased;
                settled = self.await_settled(call, target) => settled?,
                () = self.services.clock.sleep(INTERRUPT_SETTLE_TIMEOUT) => {}
            }
        }
        Ok(None)
    }

    async fn run_interrupt_and_await_terminal(
        &self,
        input: InterruptAndAwaitTerminalInput,
    ) -> Result<(), ProviderTurnControlError> {
        let call = Call {
            thread_id: &input.thread_id,
            operation: ProviderTurnControlOperation::Restart,
            provider_turn_id: &input.provider_turn_id,
        };
        let loaded = self
            .load(LoadInput {
                call,
                provider_session_id: &input.provider_session_id,
                replacement_provider_session_id: input.replacement_provider_session_id.as_deref(),
                provider_thread_id: &input.provider_thread_id,
                message_id: None,
            })
            .await?;
        let Some(session) = loaded.session else {
            // Without a live adapter no terminal event can arrive; go on to detach and start.
            if loaded.provider_turn["status"] == "running" {
                tracing::warn!(
                    thread_id = input.thread_id,
                    provider_session_id = input.provider_session_id,
                    provider_turn_id = input.provider_turn_id,
                    "Provider restart interrupt skipped; no live session for a still-projected running turn"
                );
            }
            return Ok(());
        };
        session
            .interrupt_turn(ProviderAdapterV2InterruptInput {
                provider_thread: loaded.provider_thread,
                provider_turn_id: text(&loaded.provider_turn["id"]),
                request_runtime_restart: None,
            })
            .await
            .map_err(call.adapter())?;
        let target = ProjectionProviderControlTarget {
            provider_thread_id: input.provider_thread_id.clone(),
            provider_turn_id: input.provider_turn_id.clone(),
            attempt_id: Some(input.interrupted_attempt_id.clone()),
            message_id: None,
        };
        for _ in 0..TERMINAL_READS {
            let context = self
                .services
                .projections
                .get_provider_control_context(&input.thread_id, &target)
                .await
                .map_err(call.read())?;
            let ended =
                |record: Option<Value>| record.is_some_and(|record| record["status"] != "running");
            if ended(context.provider_turn) && ended(context.attempt) {
                return Ok(());
            }
            // Ingestion commits on another thread; yielding would spend every read before it
            // does. Not the injected clock, which tests hold still.
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        Err(call.refused(format!(
            "Provider turn {} did not terminalize before restart.",
            input.provider_turn_id
        )))
    }

    /// Whether the delegated completion this message delivers is still the one its parent run
    /// waits for.
    async fn delivers_current_completion(
        &self,
        call: Call<'_>,
        message_id: &str,
        ownership: &Value,
    ) -> Result<bool, ProviderTurnControlError> {
        let parent_run_id = &ownership["parentRunId"];
        let filter = ProjectionRecordFilter {
            run_ids: Some(vec![text(parent_run_id)]),
            ..ProjectionRecordFilter::default()
        };
        let records = self
            .services
            .projections
            .get_thread_records(call.thread_id, &[ProjectionRecordField::Runs], &filter)
            .await
            .map_err(call.read())?;
        let Some(run) = records.runs.iter().find(|run| run["id"] == *parent_run_id) else {
            return Ok(false);
        };
        let cohort = &run["delegatedCompletion"];
        let delivery = &cohort["delivery"];
        Ok(cohort["disposition"] == "open"
            && delivery["messageId"] == message_id
            && delivery["generation"] == ownership["generation"]
            && delivery["taskIds"]
                .as_array()
                .is_some_and(|ids| !ids.is_empty()))
    }

    async fn run_steer(
        &self,
        input: ProviderTurnSteerInput,
    ) -> Result<(), ProviderTurnControlError> {
        let call = Call {
            thread_id: &input.thread_id,
            operation: ProviderTurnControlOperation::Steer,
            provider_turn_id: &input.provider_turn_id,
        };
        let target = ProjectionProviderControlTarget {
            provider_thread_id: input.provider_thread_id.clone(),
            provider_turn_id: input.provider_turn_id.clone(),
            attempt_id: None,
            message_id: Some(input.message_id.clone()),
        };
        let projections = &self.services.projections;
        let context = projections
            .get_provider_control_context(&input.thread_id, &target)
            .await
            .map_err(call.read())?;
        let ownership = context
            .message
            .as_ref()
            .map(|message| &message["delegatedCompletion"])
            .filter(|ownership| !ownership.is_null());
        if let Some(ownership) = ownership
            && !self
                .delivers_current_completion(call, &input.message_id, ownership)
                .await?
        {
            return Ok(());
        }
        let loaded = self
            .load(LoadInput {
                call,
                provider_session_id: &input.provider_session_id,
                replacement_provider_session_id: None,
                provider_thread_id: &input.provider_thread_id,
                message_id: Some(&input.message_id),
            })
            .await?;
        let Some(session) = loaded.session else {
            return Ok(());
        };
        let (Some(message), Some(run)) = (loaded.context.message, loaded.context.run) else {
            return Err(call.refused("The persisted steering message or target run is missing."));
        };
        let app_context = self
            .services
            .mcp_app_model_context
            .for_provider(&input.thread_id)
            .await;
        let records = message["context"]["records"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        let projected = (self.services.project_composer_context_for_provider)(
            message["text"].as_str().unwrap_or_default(),
            records,
        );
        let optional = |key: &str| message[key].as_str().map(str::to_owned);
        let steered = session
            .steer_turn(ProviderAdapterV2SteerInput {
                thread_id: input.thread_id.clone(),
                run_id: text(&run["id"]),
                provider_thread: loaded.provider_thread,
                provider_turn_id: text(&loaded.provider_turn["id"]),
                model_selection: input.model_selection.clone(),
                app_context: (!app_context.is_empty()).then_some(app_context),
                message: ProviderAdapterV2TurnMessage {
                    message_id: text(&message["id"]),
                    text: with_message_sender_note(&message, &projected),
                    attachments: message["attachments"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default(),
                    created_by: call.decode(&message["createdBy"])?,
                    creation_source: call.decode(&message["creationSource"])?,
                    scheduled_task_id: optional("scheduledTaskId"),
                    sender_thread_id: optional("senderThreadId"),
                },
            })
            .await;
        let Err(failure) = steered else {
            return Ok(());
        };
        if matches!(failure, ProviderAdapterV2Error::SteerDeclined { .. }) {
            return Err(ProviderTurnControlError {
                steer_declined: Some(true),
                ..call.adapter()(failure)
            });
        }
        let current = projections
            .get_provider_control_context(&input.thread_id, &target)
            .await
            .map_err(call.read())?;
        let completed = current
            .provider_turn
            .is_some_and(|turn| turn["status"] == "completed");
        Err(ProviderTurnControlError {
            turn_completed: Some(completed),
            ..call.adapter()(failure)
        })
    }

    async fn run_apply_model_selection(
        &self,
        input: ApplyModelSelectionInput,
    ) -> Result<(), ProviderTurnApplyError> {
        let RunningTurnContext {
            provider_thread,
            provider_turn,
            ..
        } = self
            .services
            .projections
            .get_running_turn_context(&input.thread_id)
            .await
            .map_err(ProviderTurnApplyError::Projection)?;
        let Some(provider_thread) = provider_thread.filter(|thread| {
            thread["id"] == input.provider_thread_id.as_str()
                && thread["providerSessionId"] == input.provider_session_id.as_str()
                && provider_turn.is_some()
        }) else {
            return Ok(());
        };
        let session = self
            .services
            .sessions
            .get(&input.provider_session_id)
            .await
            .map_err(ProviderTurnApplyError::Session)?;
        let applied = session.and_then(|session| {
            session.apply_model_selection(ProviderAdapterV2ApplyModelSelectionInput {
                provider_thread,
                model_selection: input.model_selection,
            })
        });
        match applied {
            Some(applied) => applied.await.map_err(ProviderTurnApplyError::Adapter),
            None => Ok(()),
        }
    }

    async fn run_apply_thread_title(
        &self,
        input: ApplyThreadTitleInput,
    ) -> Result<(), ProviderTurnApplyError> {
        let records = self
            .services
            .projections
            .get_thread_records(
                &input.thread_id,
                &[ProjectionRecordField::ProviderThreads],
                &ProjectionRecordFilter::default(),
            )
            .await
            .map_err(ProviderTurnApplyError::Projection)?;
        let active = &records.thread["activeProviderThreadId"];
        let Some(provider_thread) = records
            .provider_threads
            .into_iter()
            .find(|candidate| candidate["id"] == *active)
        else {
            return Ok(());
        };
        let Some(provider_session_id) = provider_thread["providerSessionId"]
            .as_str()
            .filter(|id| !id.is_empty())
        else {
            return Ok(());
        };
        let session = self
            .services
            .sessions
            .get(provider_session_id)
            .await
            .map_err(ProviderTurnApplyError::Session)?;
        let applied = session.and_then(|session| {
            session.apply_thread_title(ProviderAdapterV2ApplyThreadTitleInput {
                provider_thread,
                title: input.title,
            })
        });
        match applied {
            Some(applied) => applied.await.map_err(ProviderTurnApplyError::Adapter),
            None => Ok(()),
        }
    }
}

impl ProviderTurnControlServiceV2Shape for ProviderTurnControlServiceV2 {
    fn interrupt(
        &self,
        input: ProviderTurnInterruptInput,
    ) -> Controlled<'_, Option<ProviderAdapterV2SubagentOutcome>> {
        Box::pin(self.run_interrupt(input))
    }

    fn steer(&self, input: ProviderTurnSteerInput) -> Controlled<'_, ()> {
        Box::pin(self.run_steer(input))
    }

    fn apply_model_selection(&self, input: ApplyModelSelectionInput) -> Applied<'_> {
        Box::pin(self.run_apply_model_selection(input))
    }

    fn apply_thread_title(&self, input: ApplyThreadTitleInput) -> Applied<'_> {
        Box::pin(self.run_apply_thread_title(input))
    }

    fn interrupt_and_await_terminal(
        &self,
        input: InterruptAndAwaitTerminalInput,
    ) -> Controlled<'_, ()> {
        Box::pin(self.run_interrupt_and_await_terminal(input))
    }
}

#[cfg(test)]
mod tests;
