//! The expected sentences are what `userFacingDispatchErrorMessage` answers for the same refusals.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_store::control_reads::{ControlReadError, ReadCause};
use serde_json::json;

use super::user_facing_orchestrator_error_message as sentence;
use crate::command_policy::{CommandPolicyCapability, CommandPolicyCapabilityUnsupportedError};
use crate::orchestrator::closure::{dispatch_error, or_die};
use crate::orchestrator::prelude::*;
use crate::orchestrator::thread_fork::tests::{fork, side_chat, world_with_a_finished_run};
use crate::orchestrator::world::{World, claude, create, message, on};
use crate::provider_switch_service::{ProviderSwitchPlanCause, ProviderSwitchPlanError};

const DATABASE: &str = "The Ortres server could not complete this database request. Retry once; if it still fails, check the server logs for the database error.";

fn refused_with(cause: impl Into<crate::event_sink::write_effect::WriteCause>) -> Option<String> {
    let command = json!({"commandId": "c", "type": "message.dispatch"});
    sentence(&dispatch_error(&command, cause))
}

fn switch_failed(cause: ProviderSwitchPlanCause) -> ProviderSwitchPlanError {
    ProviderSwitchPlanError {
        thread_id: "a".into(),
        target_provider_instance_id: "nope".into(),
        cause: Box::new(cause),
    }
}

#[tokio::test]
async fn a_side_chat_of_a_side_chat_says_so() {
    let world = world_with_a_finished_run().await;
    world.dispatch(&side_chat("a", "b")).await.unwrap();
    let refused = world
        .refused(&fork("b", "c", json!({"sideChat": true})))
        .await;
    assert_eq!(
        sentence(&refused).as_deref(),
        Some("A side chat cannot start another side chat.")
    );
}

#[tokio::test]
async fn a_refusal_with_a_text_cause_says_that_text() {
    let world = world_with_a_finished_run().await;
    world
        .dispatch(&on("a", "thread.delete", json!({})))
        .await
        .unwrap();
    let refused = world.refused(&fork("a", "b", json!({}))).await;
    assert_eq!(sentence(&refused).as_deref(), Some("Thread a was deleted."));
}

#[tokio::test]
async fn a_policy_rejection_names_the_provider() {
    let world = World::new().await;
    let thread = json!({"modelSelection": claude()});
    world.dispatch(&create("a", thread)).await.unwrap();
    world.dispatch(&message("a", "1", json!({}))).await.unwrap();
    let turns = json!({"supportsInterrupt": false});
    world.attached("a", 1, json!({"turns": turns})).await;
    let run = world.running("a", 1).await;
    let stop = on("a", "run.interrupt", json!({"runId": run["id"]}));
    let refused = world.refused(&stop).await;
    assert_eq!(
        sentence(&refused).as_deref(),
        Some("Claude cannot stop a run once it has started.")
    );
    let direct = CommandPolicyCapabilityUnsupportedError {
        command_id: "c".into(),
        thread_id: "a".into(),
        provider_instance_id: "claude".into(),
        capability: CommandPolicyCapability::Interrupt,
        detail: "x".into(),
    };
    assert_eq!(refused_with(direct), sentence(&refused));
}

#[tokio::test]
async fn a_database_failure_hides_what_sqlite_said() {
    let world = world_with_a_finished_run().await;
    world.sql("DROP TABLE orchestration_events;").await;
    let refused = world
        .dispatch(&message("a", "2", json!({})))
        .await
        .expect_err("the command fails");
    assert_eq!(sentence(&refused).as_deref(), Some(DATABASE), "{refused:?}");
}

#[test]
fn a_failed_read_hides_what_sqlite_said() {
    let failed = rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(1),
        Some("no such table: secret".into()),
    );
    let read = ControlReadError::read("a", ReadCause::Sql(failed));
    assert_eq!(refused_with(read).as_deref(), Some(DATABASE));
}

#[test]
fn a_plan_refusal_says_its_reason() {
    let reason = "The target provider instance is unavailable.";
    let failed = switch_failed(ProviderSwitchPlanCause::Rejected(reason.into()));
    assert_eq!(refused_with(failed).as_deref(), Some(reason));
}

#[test]
fn a_provider_error_says_what_its_deepest_cause_says() {
    let protocol = ProviderAdapterV2Error::Protocol {
        driver: "codex".into(),
        detail: "the stream broke".into(),
        reason: None,
        payload: None,
        cause: None,
    };
    let start = ProviderAdapterV2Error::TurnStart {
        driver: "codex".into(),
        thread_id: "t".into(),
        provider_thread_id: "p".into(),
        run_id: "r".into(),
        cause: Some(Box::new(protocol.to_cause())),
        refused_before_prompt: None,
    };
    assert_eq!(
        refused_with(start).as_deref(),
        Some("codex provider protocol error: the stream broke.")
    );
    let in_use = ProviderAdapterV2Error::ThreadInUse {
        driver: "codex".into(),
        provider_thread_id: "p".into(),
        detail: "In use elsewhere.".into(),
        cause: Box::new(json!({"message": "thread p already has an active writer"})),
    };
    // The deepest message wins, so the refusal's own says why, as in Node.
    assert_eq!(
        refused_with(in_use).as_deref(),
        Some("thread p already has an active writer")
    );
}

#[test]
fn a_defect_keeps_its_sentence() {
    let command = json!({"commandId": "c", "type": "message.dispatch"});
    let refused = or_die(&command)("The plan broke.");
    assert_eq!(sentence(&refused).as_deref(), Some("The plan broke."));
}

#[test]
fn answers_none_where_typescript_answers_undefined() {
    let failed = switch_failed(ProviderSwitchPlanCause::Invalid("missing field".into()));
    assert_eq!(refused_with(failed), None);
}

#[test]
fn a_refused_command_that_was_refused_before_repeats_the_receipt() {
    let refused = OrchestratorError::CommandPreviouslyRejected {
        command_id: "c".into(),
        command_type: "x".into(),
        detail: "No.".into(),
    };
    assert_eq!(
        sentence(&refused).as_deref(),
        Some("Command c was previously rejected: No.")
    );
}
