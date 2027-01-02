//! What `makeOrchestrator` closes over, and the calls every command function makes.

use std::error::Error;
use std::fmt;
use std::sync::Arc;
#[cfg(test)]
use std::{cell::RefCell, collections::HashMap};

use ortres_provider::provider_core::server_id_allocator::allocate::EventInput;
use ortres_shared::keyed_lock::{self, KeyedLock};
use ortres_store::payload_scalars::format_iso_millis;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Map, Value, json};

use super::errors::OrchestratorError;
use super::helpers::{command_thread_id, text};
use super::projection_store::ProjectionStore;
use super::services::OrchestratorServices;
use crate::dispatch_mode_limit::RuntimeModeCeiling;
use crate::effect_outbox::PendingOrchestrationEffectV2;
use crate::event_sink::write_effect::{CancelUnsettledEffects, WriteCause};
use crate::provider_switch_service::ProviderSwitchServiceV2;

pub(crate) type Events = Vec<Value>;
pub(crate) type Effects = Vec<PendingOrchestrationEffectV2>;
pub(crate) type Dispatched<T = ()> = Result<T, OrchestratorError>;

/// What `dispatchOnce` answers.
#[derive(Debug, Default)]
pub(crate) struct Plan {
    pub events: Events,
    pub effects: Effects,
    pub cancel_unsettled_effects: Option<CancelUnsettledEffects>,
    pub update_delegated_completion_only_run_id: Option<String>,
}

pub(crate) struct Orchestrator {
    pub services: OrchestratorServices,
    pub projection_store: ProjectionStore,
    pub provider_switch_service: ProviderSwitchServiceV2,
    pub runtime_mode_ceiling: Option<RuntimeModeCeiling>,
    pub(super) message_intake: KeyedLock<String>,
}

impl Orchestrator {
    pub(super) fn new(services: OrchestratorServices) -> Self {
        Self {
            projection_store: ProjectionStore::new(
                services.sql.clone(),
                Arc::clone(&services.render_attachment_ids),
            ),
            provider_switch_service: ProviderSwitchServiceV2::new(Arc::clone(
                &services.provider_adapters,
            )),
            runtime_mode_ceiling: services.managed_policy.as_ref().and_then(|policy| {
                Some(RuntimeModeCeiling {
                    organization: policy.organization.clone(),
                    max_runtime_mode: super::mode_limit::limit_mode(policy.max_runtime_mode?),
                })
            }),
            message_intake: keyed_lock::make(),
            services,
        }
    }

    /// `DateTime.now`, as the ISO text that records and events hold.
    pub(crate) fn now(&self) -> String {
        format_iso_millis(self.services.clock.now())
    }

    /// `makeEvent`: `event` is a domain event without its `id`.
    pub(crate) fn make_event(&self, command: &Value, mut event: Value) -> Value {
        let id = self.services.id_allocator.event(EventInput {
            thread_id: text(&event, "threadId"),
            command_id: text(command, "commandId"),
            provider_session_id: None,
        });
        event["id"] = Value::String(id);
        event
    }

    /// `emit(events, command)(event)`. The TypeScript order of calls is the order of ids.
    pub(crate) fn emit(&self, events: &mut Events, command: &Value, event: Value) {
        let event = self.make_event(command, event);
        events.push(event);
    }

    /// `loadProjectionForCommand`.
    pub(crate) async fn load_projection_for_command(
        &self,
        command: &Value,
        fields: &[ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> Dispatched<ThreadRecords> {
        let thread_id = thread_id(command);
        #[cfg(test)]
        COMMAND_READ_FILTERS.with(|filters| {
            filters
                .borrow_mut()
                .entry(command_type(command).to_owned())
                .or_default()
                .push((fields.to_vec(), filter.clone()));
        });
        self.projection_store
            .get_thread_records(thread_id, fields, filter)
            .await
            .map_err(projection_error(thread_id))
    }
}

/// `commandId`.
pub(crate) fn command_id(command: &Value) -> &str {
    text(command, "commandId").unwrap_or_default()
}

/// `type`.
pub(crate) fn command_type(command: &Value) -> &str {
    text(command, "type").unwrap_or_default()
}

/// The thread a command is dispatched on: `commandThreadId(command)`.
pub(crate) fn thread_id(command: &Value) -> &str {
    command_thread_id(command).unwrap_or_default()
}

#[cfg(test)]
type ReadFilters = HashMap<String, Vec<(Vec<ProjectionRecordField>, ProjectionRecordFilter)>>;

#[cfg(test)]
thread_local! {
    static COMMAND_READ_FILTERS: RefCell<ReadFilters> = RefCell::new(HashMap::new());
}

#[cfg(test)]
pub(crate) fn command_read_filters(
    command_type: &str,
) -> Vec<(Vec<ProjectionRecordField>, ProjectionRecordFilter)> {
    COMMAND_READ_FILTERS.with(|filters| {
        let mut filters = filters.borrow_mut();
        let recorded = filters.get(command_type).cloned().unwrap_or_default();
        filters.insert(command_type.to_owned(), Vec::new());
        recorded
    })
}

/// A text that the contract requires.
pub(crate) fn required<'a>(row: &'a Value, key: &str) -> &'a str {
    text(row, key).unwrap_or_default()
}

/// `...(value === undefined ? {} : { [key]: value })`, for [`super::helpers::spread`].
pub(crate) fn optional(key: &str, value: Option<impl Into<Value>>) -> Value {
    let mut fields = Map::new();
    if let Some(value) = value {
        fields.insert(key.to_owned(), value.into());
    }
    Value::Object(fields)
}

/// A list of a [`ProjectionRecordFilter`].
pub(crate) fn strings(values: &[&str]) -> Option<Vec<String>> {
    Some(values.iter().map(|value| (*value).to_owned()).collect())
}

/// `new OrchestratorDispatchError({ commandId, commandType, cause })`.
pub(crate) fn dispatch_error(command: &Value, cause: impl Into<WriteCause>) -> OrchestratorError {
    OrchestratorError::Dispatch {
        command_id: command_id(command).to_owned(),
        command_type: command_type(command).to_owned(),
        cause: Some(cause.into()),
    }
}

/// `mapDispatchError(command)`, for `map_err`.
pub(crate) fn map_dispatch_error<Cause: Into<WriteCause>>(
    command: &Value,
) -> impl FnOnce(Cause) -> OrchestratorError {
    let error = OrchestratorError::Dispatch {
        command_id: command_id(command).to_owned(),
        command_type: command_type(command).to_owned(),
        cause: None,
    };
    move |cause| match error {
        OrchestratorError::Dispatch {
            command_id,
            command_type,
            ..
        } => OrchestratorError::Dispatch {
            command_id,
            command_type,
            cause: Some(cause.into()),
        },
        error => error,
    }
}

/// `mapDelegatedCompletionError`, for `map_err`.
pub(crate) fn map_delegated_completion_error<Cause: Into<WriteCause>>(
    cause: Cause,
) -> OrchestratorError {
    dispatch_error(
        &json!({
            "type": "delegated_task.completion-delivery",
            "commandId": "command:system:delegated-completion-delivery",
        }),
        cause,
    )
}

/// `new OrchestratorProjectionError({ threadId, cause })`, for `map_err`.
pub(crate) fn projection_error<Cause: Into<WriteCause>>(
    thread_id: &str,
) -> impl FnOnce(Cause) -> OrchestratorError + use<Cause> {
    let thread_id = thread_id.to_owned();
    move |cause| OrchestratorError::Projection {
        thread_id,
        cause: Some(cause.into()),
    }
}

/// `dispatchUnsupported`.
pub(crate) fn dispatch_unsupported(command: &Value) -> OrchestratorError {
    OrchestratorError::Dispatch {
        command_id: command_id(command).to_owned(),
        command_type: command_type(command).to_owned(),
        cause: None,
    }
}

/// The cause of [`unported`]: the TypeScript function that a later issue ports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unported(pub &'static str);

impl fmt::Display for Unported {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{} is not ported yet.", self.0)
    }
}

impl Error for Unported {}

/// A failure that TypeScript turns into a defect with `Effect.orDie`. `Effect.catch` never sees one:
/// a command that ends with it stores no rejection, and a queued run stays queued.
#[derive(Debug)]
pub struct Defect(pub WriteCause);

impl fmt::Display for Defect {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl Error for Defect {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        self.0.source()
    }
}

/// `Effect.orDie` in the plan of `command`, for `map_err`.
pub(crate) fn or_die<Cause: Into<WriteCause>>(
    command: &Value,
) -> impl FnOnce(Cause) -> OrchestratorError {
    let map_defect = map_dispatch_error(command);
    move |cause| map_defect(Defect(cause.into()))
}

fn has_cause<Cause: Error + 'static>(error: &OrchestratorError) -> bool {
    let mut current: Option<&(dyn Error + 'static)> = Some(error);
    while let Some(cause) = current {
        if cause.is::<Cause>() {
            return true;
        }
        current = cause.source();
    }
    false
}

/// Whether the error comes from a function that is not ported, however many errors wrap it.
pub(crate) fn is_unported(error: &OrchestratorError) -> bool {
    has_cause::<Unported>(error)
}

/// Whether the error comes from a [`Defect`], however many errors wrap it.
pub(crate) fn is_defect(error: &OrchestratorError) -> bool {
    has_cause::<Defect>(error)
}

/// The open functions that a test reached, also those of a reaction, whose errors are only logged.
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reached {
    /// The first of them.
    pub function: &'static str,
    /// Whether the test's own call reached one, and not only a reaction.
    pub by_call: bool,
}

#[cfg(test)]
thread_local! {
    pub(crate) static REACHED: std::cell::Cell<Option<Reached>> =
        const { std::cell::Cell::new(None) };
}

fn missing(function: &'static str) -> Unported {
    #[cfg(test)]
    {
        let first = REACHED.get();
        // A reaction runs in a task of its own, and a test does not.
        let by_call = tokio::task::try_id().is_none();
        REACHED.set(Some(Reached {
            function: first.map_or(function, |first| first.function),
            by_call: by_call || first.is_some_and(|first| first.by_call),
        }));
    }
    Unported(function)
}

/// `dispatchUnsupported`, naming the function that is missing.
pub(crate) fn unported(command: &Value, function: &'static str) -> OrchestratorError {
    dispatch_error(command, missing(function))
}

/// [`unported`] for a function that no command calls.
pub(crate) fn unported_system(function: &'static str) -> OrchestratorError {
    dispatch_error(
        &json!({"type": "system", "commandId": "command:system:unported"}),
        missing(function),
    )
}
