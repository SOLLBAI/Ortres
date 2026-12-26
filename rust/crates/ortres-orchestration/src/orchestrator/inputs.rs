//! The inputs and answers that functions of different files pass to each other.

#![allow(unused_imports)]

use futures::future::BoxFuture;
use serde_json::Value;

pub(crate) use super::delegated_child::finalize::FinalizeAppOwnedSubagent;
pub(crate) use super::delegated_child::finalize_task::FinalizeAppOwnedSubagentTask;
pub(crate) use super::delegated_child::read_controls::{
    ReadDelegatedChildControls, progress_after_turn,
};
pub(crate) use super::delegated_delivery::accept::AcceptDelegatedCompletionDelivery;
pub(crate) use super::delegated_delivery::cohort::{
    DisposeAllDelegatedCompletionCohorts, DisposeDelegatedCompletionCohort,
};
pub(crate) use super::delegated_delivery::plan::PlanDelegatedCompletionDelivery;
pub(crate) use super::delegated_delivery::records::DelegatedCompletionPlanRecords;
pub(crate) use super::delegated_recovery::cancel_task::CancelDelegatedTask;
pub(crate) use super::delegated_recovery::recover_task::RecoverDelegatedTask;
pub(crate) use super::queue::StartNextQueuedRun;
pub(crate) use super::queue::queued_run_cancel::Disposes;
pub(crate) use super::steer::steer_into_run::SteerIntoRun;
pub(crate) use super::stop::cancel_idle_orphans::CancelIdleOrphans;
pub(crate) use super::stop::end_native_subagent_trees::EndNativeSubagentTrees;
pub(crate) use super::stop::hold_stopped_thread::HoldStoppedThread;
pub(crate) use super::stop::mark_stopped_run::MarkStoppedRun;
pub(crate) use super::stop::settle_background_work::SettleBackgroundWork;
pub(crate) use super::stop::settle_interrupted_run::SettleInterruptedRun;
pub(crate) use super::stop::stop_run_for_queued_command::StopRunForQueuedCommand;
pub(crate) use super::stop::write_app_owned_task::WriteAppOwnedTask;

use super::errors::OrchestratorError;
use super::helpers::OrchestratorV2DispatchResult;

/// What `emitGuestMessageSent` answers: the text to send and the guest it is from.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct GuestSend {
    pub text: String,
    pub guest: Value,
}

/// The `dispatch` that `cancelDelegatedTask` lends to `stopDescendants`.
pub type DispatchDescendant<'a> = Box<
    dyn Fn(Value) -> BoxFuture<'a, Result<OrchestratorV2DispatchResult, OrchestratorError>>
        + Send
        + Sync
        + 'a,
>;

/// The `stopDescendants` of `cancelDelegatedTask`.
pub type StopDescendants<'a> = Box<
    dyn for<'b> FnOnce(DispatchDescendant<'b>) -> BoxFuture<'b, Result<(), OrchestratorError>>
        + Send
        + 'a,
>;

/// What `planDelegatedCompletionDelivery` answers.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PlannedDelivery {
    pub task: Value,
    pub parent_run: Option<Value>,
    pub message: Option<Value>,
    pub offer: bool,
}
