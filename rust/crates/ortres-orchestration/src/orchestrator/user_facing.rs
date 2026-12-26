//! Turns an [`OrchestratorError`] and its causes into the error graph that
//! `UserFacingErrors.ts` walks.

use std::error::Error;

use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_core::server_adapter_driver::ProviderAdapterDriverCreateError;
use ortres_store::control_reads::{
    ControlReadError, ProjectionStoreReadError, ProjectionStoreSetupError, ProjectionStoreV2Error,
    ReadCause,
};
use ortres_store::errors::{PersistenceDecodeError, PersistenceSqlError, sqlite_error_cause};
use ortres_store::project_store::{ProjectStoreCause, ProjectStoreV2Error};
use ortres_store::projection_apply::{ApplyCause, ProjectionStoreApplyEventError};
use serde_json::{Value, json};

use super::closure::Defect;
use super::errors::OrchestratorError;
use crate::attachment_claims::AttachmentClaimError;
use crate::checkpoint_capture_service::CheckpointCaptureExecutionError;
use crate::checkpoint_restore_stores::RestoreSafetyStoreError;
use crate::checkpoint_rollback_service::service::RollbackCause;
use crate::command_output_hub::OrchestrationV2CommandOutputError;
use crate::command_policy::CommandPolicyCapabilityUnsupportedError;
use crate::command_receipt_store::{
    CommandReceiptStoreReadError, CommandReceiptStoreV2Error, CommandReceiptStoreWriteError,
};
use crate::context_handoff_service::ContextHandoffPrepareError;
use crate::effect_outbox::EffectOutboxError;
use crate::event_sink::{EventSinkStreamError, EventSinkWriteError};
use crate::event_store::{
    EventStoreAppendEventsError, EventStoreReadEventsError, EventStoreV2Error,
};
use crate::provider_adapter_registry::ProviderAdapterRegistryV2Error;
use crate::provider_commit_batch::BoxError;
use crate::provider_event_ingestor::ProviderEventIngestorV2Error;
use crate::provider_session_manager::ProviderSessionManagerV2Error;
use crate::provider_switch_service::{ProviderSwitchPlanCause, ProviderSwitchPlanError};
use crate::provider_turn_control_service::{ProviderTurnApplyError, ProviderTurnControlError};
use crate::resource_cleanup_service::ResourceCleanupError;
use crate::run_execution_service::{
    RunExecutionCause, RunExecutionIngestError, RunExecutionServiceV2Error, RunExecutionStartError,
    with_sql_errors,
};
use crate::runtime_policy::RuntimePolicyV2Error;
use crate::runtime_request_service::RuntimeRequestResponseExecutionError;
use crate::thread_fork_service::ThreadForkPlanError;
use crate::turn_item_position_store::TurnItemPositionStoreError;
use crate::user_facing_errors::user_facing_dispatch_error_message;

/// `userFacingDispatchErrorMessage`, of an error of the orchestrator. `None` where TypeScript
/// answers `undefined`: the caller says what it says then.
pub fn user_facing_orchestrator_error_message(error: &OrchestratorError) -> Option<String> {
    let mut graph = with_sql_errors(error_graph(error));
    drop_instance_details(&mut graph);
    user_facing_dispatch_error_message(&graph)
}

/// TypeScript reads only `message` of an `Error` instance; `detail` counts on plain objects.
fn drop_instance_details(value: &mut Value) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(drop_instance_details),
        Value::Object(fields) => {
            if fields.contains_key("_tag") && fields.contains_key("message") {
                fields.remove("detail");
            }
            for key in ["cause", "error", "errors"] {
                if let Some(child) = fields.get_mut(key) {
                    drop_instance_details(child);
                }
            }
        }
        _ => {}
    }
}

fn link(message: impl ToString, cause: Option<Value>) -> Value {
    let mut value = json!({ "message": message.to_string() });
    if let Some(cause) = cause {
        value["cause"] = cause;
    }
    value
}

/// A class that declares no message.
fn silent(cause: Option<Value>) -> Value {
    link("", cause)
}

fn text(cause: &Option<String>) -> Option<Value> {
    cause.as_deref().map(Value::from)
}

fn sql(cause: &rusqlite::Error) -> Value {
    json!({ "_tag": "SqlError", "cause": sqlite_error_cause(cause) })
}

/// A text of a Rust decoder is not the one Node's schema gives, so it never reaches the user.
fn read(error: &ProjectionStoreReadError) -> Value {
    let cause = match &error.cause {
        ReadCause::Sql(cause) => Some(sql(cause)),
        ReadCause::Rejected | ReadCause::HandBack => None,
    };
    link(error, cause)
}

fn setup(error: &ProjectionStoreSetupError) -> Value {
    link(error, error.cause.as_ref().map(sql))
}

fn control_read(error: &ControlReadError) -> Value {
    match error {
        ControlReadError::ThreadNotFound(error) => link(error, None),
        ControlReadError::Read(error) => read(error),
    }
}

fn project_store(error: &ProjectStoreV2Error) -> Value {
    let cause = match &error.cause {
        ProjectStoreCause::Sql(cause) => Some(sql(cause)),
        ProjectStoreCause::Json(_) | ProjectStoreCause::StoredColumn(_) => None,
    };
    link(error, cause)
}

fn apply_event(error: &ProjectionStoreApplyEventError) -> Value {
    let cause = match &error.cause {
        ApplyCause::Sql(cause) => Some(sql(cause)),
        ApplyCause::ThreadNotFound(thread_id) => {
            Some(link(ControlReadError::thread_not_found(thread_id), None))
        }
        ApplyCause::Json(_) | ApplyCause::StoredPayload(_) => None,
    };
    link(error, cause)
}

fn registry(error: &ProviderAdapterRegistryV2Error) -> Value {
    match error {
        ProviderAdapterRegistryV2Error::Lookup { .. } => link(error, None),
        ProviderAdapterRegistryV2Error::Metadata { cause, .. } => silent(Some(cause.to_cause())),
        ProviderAdapterRegistryV2Error::DriverCreate(error) => driver_create(error),
    }
}

fn driver_create(error: &ProviderAdapterDriverCreateError) -> Value {
    link(error, text(&error.cause))
}

fn rollback(error: &RollbackCause) -> Value {
    match error {
        RollbackCause::Store(error) => restore_store(error),
        RollbackCause::Policy(error) => runtime_policy(error),
        RollbackCause::Session(error) => error.to_cause().0,
        RollbackCause::Adapter(error) => error.to_cause(),
        RollbackCause::Restore(cause) | RollbackCause::Service(cause) => cause.0.clone(),
        RollbackCause::Write(error) => link(error, error.cause.clone()),
    }
}

fn restore_store(error: &RestoreSafetyStoreError) -> Value {
    match error {
        RestoreSafetyStoreError::Projection(error) => control_read(error),
        RestoreSafetyStoreError::Project(error) => project_store(error),
        RestoreSafetyStoreError::Io(_) | RestoreSafetyStoreError::ShellSnapshot => {
            link(error, None)
        }
    }
}

fn runtime_policy(error: &RuntimePolicyV2Error) -> Value {
    match error {
        RuntimePolicyV2Error::Resolve { cause, .. } => link(error, text(cause)),
        RuntimePolicyV2Error::AboveCeiling { .. } => link(error, None),
    }
}

fn run_cause(cause: &Option<RunExecutionCause>) -> Option<Value> {
    cause.as_ref().map(|cause| cause.0.clone())
}

fn error_graph(error: &(dyn Error + 'static)) -> Value {
    macro_rules! when {
        ($class:ty, |$found:ident| $graph:expr) => {
            if let Some($found) = error.downcast_ref::<$class>() {
                return $graph;
            }
        };
    }
    /// The classes whose `cause` is already JSON.
    macro_rules! with_cause {
        ($($class:ty),+) => {
            $(when!($class, |found| link(found, found.cause.clone()));)+
        };
    }
    /// The classes whose `cause` is a text.
    macro_rules! with_text_cause {
        ($($class:ty),+) => {
            $(when!($class, |found| link(found, text(&found.cause)));)+
        };
    }
    with_cause!(
        EventSinkWriteError,
        EventSinkStreamError,
        CommandReceiptStoreWriteError,
        CommandReceiptStoreReadError,
        EffectOutboxError,
        EventStoreAppendEventsError,
        PersistenceSqlError,
        PersistenceDecodeError,
        OrchestrationV2CommandOutputError,
        AttachmentClaimError
    );
    with_text_cause!(CheckpointCaptureExecutionError, ContextHandoffPrepareError);

    when!(OrchestratorError, |found| link(
        found,
        found.cause().map(|cause| error_graph(cause.as_ref()))
    ));
    when!(Defect, |found| error_graph(found.0.as_ref()));
    when!(BoxError, |found| error_graph(found.as_ref()));
    when!(rusqlite::Error, |found| sql(found));
    // The wrapper's own message says what failed; a decoder's text is not Node's.
    when!(serde_json::Error, |_found| Value::Null);
    when!(RunExecutionCause, |found| found.0.clone());
    when!(ProviderAdapterV2Error, |found| found.to_cause());
    when!(ProviderSessionManagerV2Error, |found| found.to_cause().0);
    when!(ProviderTurnControlError, |found| {
        let mut value = found.to_cause().0;
        value["message"] = json!("");
        value
    });
    when!(ProviderTurnApplyError, |found| match found {
        ProviderTurnApplyError::Projection(error) => control_read(error),
        ProviderTurnApplyError::Session(error) => error.to_cause().0,
        ProviderTurnApplyError::Adapter(error) => error.to_cause(),
    });
    when!(ProviderSwitchPlanError, |found| silent(
        match found.cause.as_ref() {
            ProviderSwitchPlanCause::Rejected(reason) => Some(json!(reason)),
            ProviderSwitchPlanCause::Adapter(error) => Some(error.to_cause()),
            ProviderSwitchPlanCause::Invalid(_) => None,
        }
    ));
    when!(ThreadForkPlanError, |found| silent(found.cause.clone()));
    when!(CommandPolicyCapabilityUnsupportedError, |found| json!({
        "_tag": "CommandPolicyCapabilityUnsupportedError",
        "providerInstanceId": found.provider_instance_id,
        "capability": found.capability,
        "message": found.to_string(),
    }));
    when!(TurnItemPositionStoreError, |found| silent(text(
        &found.cause
    )));
    when!(ResourceCleanupError, |found| silent(Some(
        found.cause.clone()
    )));
    when!(RuntimePolicyV2Error, |found| runtime_policy(found));
    when!(ProviderAdapterRegistryV2Error, |found| registry(found));
    when!(ProviderAdapterDriverCreateError, |found| driver_create(
        found
    ));
    when!(RuntimeRequestResponseExecutionError, |found| link(
        found,
        run_cause(&found.cause)
    ));
    when!(RunExecutionStartError, |found| link(
        found,
        run_cause(&found.cause)
    ));
    when!(RunExecutionIngestError, |found| link(
        found,
        run_cause(&found.cause)
    ));
    when!(RunExecutionServiceV2Error, |found| match found {
        RunExecutionServiceV2Error::Start(error) => link(error, run_cause(&error.cause)),
        RunExecutionServiceV2Error::Ingest(error) => link(error, run_cause(&error.cause)),
    });
    when!(ProviderEventIngestorV2Error, |found| {
        RunExecutionCause::from(found.clone()).0
    });
    when!(CommandReceiptStoreV2Error, |found| match found {
        CommandReceiptStoreV2Error::Write(error) => link(error, error.cause.clone()),
        CommandReceiptStoreV2Error::Read(error) => link(error, error.cause.clone()),
    });
    when!(EventStoreReadEventsError, |found| link(
        found,
        found.cause.clone()
    ));
    when!(EventStoreV2Error, |found| match found {
        EventStoreV2Error::AppendEvents(error) => link(error, error.cause.clone()),
        EventStoreV2Error::ReadEvents(error) => link(error, error.cause.clone()),
    });
    when!(ControlReadError, |found| control_read(found));
    when!(ProjectionStoreReadError, |found| read(found));
    when!(ProjectionStoreSetupError, |found| setup(found));
    when!(ProjectionStoreApplyEventError, |found| apply_event(found));
    when!(ProjectionStoreV2Error, |found| match found {
        ProjectionStoreV2Error::Setup(error) => setup(error),
        ProjectionStoreV2Error::ApplyEvent(error) => apply_event(error),
        ProjectionStoreV2Error::ThreadNotFound(error) => link(error, None),
        ProjectionStoreV2Error::Read(error) => read(error),
    });
    when!(ProjectStoreV2Error, |found| project_store(found));
    when!(RollbackCause, |found| rollback(found));
    when!(RestoreSafetyStoreError, |found| restore_store(found));

    link(error, error.source().map(error_graph))
}

#[cfg(test)]
#[path = "user_facing_tests.rs"]
mod tests;
