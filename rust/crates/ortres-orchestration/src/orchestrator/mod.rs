//! Ports `orchestration-v2/Orchestrator.ts`: every command that changes a thread.
//!
//! # WRITING-A-COMMAND
//!
//! A command that answers `unported(…)` is one function in one file. Port it there and leave its
//! signature, the arm in `dispatch_once` and the frame as they are.
//!
//! - Start from `use crate::orchestrator::prelude::*;`. Read through `self.projection_store`. The
//!   small TypeScript functions are in `helpers`, in snake_case, and what the orchestrator takes in
//!   is in `self.services`. Look there and in `ortres-provider` before you write one.
//! - Plan only: push to `events` with `self.emit(events, command, json!({…}))`, and to `effects`.
//!   Never write to the store. The caller commits both with the receipt, or none of them. To see
//!   your own events, read with `get_projection_with_pending_events`.
//! - In `thread_mutation/`, emit with `emit_updated_thread` and refuse with `refuse_archived`.
//!   `self.emit` alone misses what TypeScript does after each of these commands: it frees the files
//!   of a guest share that ended, and tells the provider a new title. Such a command sees one
//!   thread; `dispatch_once.rs` and `thread_archive.rs` send an archive on to the side chats.
//! - Change a record with `spread(record, json!({…}))`, never field by field. An absent key is
//!   `undefined`, and `null` is `null`. Records are in their stored form: the wake source that
//!   TypeScript calls `command` is `background_command`, and `subagent` is `background_task` with
//!   `work: "subagent"`. A command may still have the short names. The sink stores the long ones.
//! - The time is `self.now()`, the ids come from `self.services.id_allocator` or `derive`.
//! - Refuse with `dispatch_error(command, "text")`, map a failed read with `projection_error(id)`
//!   and any other failure with `map_dispatch_error(command)`. The texts are TypeScript's.
//!   `Effect.orDie` is `or_die(command)`, whose error stores no rejection.
//! - The locks are held already, see `dispatch`. Taking one here waits for ever.
//! - Filter a list before you decode its items, so that one unknown item fails nothing.
//! - A part that belongs to another issue stays `unported(command, "tsName")`.
//! - End your file with `#[cfg(test)] mod tests;`, and put the TypeScript cases in
//!   `<your file>/tests.rs`. They run on `world::World`; `thread_create/tests.rs` is an example.
//!   Store what a command without a port would leave behind with `world.write(vec![event])`.
//! - `world/waiting.txt` says how far each recorded sequence does what Node did, and what it waits
//!   for. After a port, run `UPDATE_WAITING=1 cargo test … recorded_sequences` and commit the list.
//!   Its lines go or their numbers grow, else it is not written. After a merge, run it again.

#![allow(dead_code)]

mod cards;
mod checkpoint_rollback;
mod checkpoint_rollback_fail;
pub(crate) mod closure;
mod command_fields;
mod command_projection;
mod delegated_child;
mod delegated_delivery;
mod delegated_recovery;
mod delegation;
mod dispatch;
mod dispatch_once;
mod errors;
mod goal;
mod guest_share;
pub(crate) mod helpers;
mod ids;
mod inputs;
pub(crate) mod message;
pub(crate) mod mode_limit;
pub(crate) mod policy_views;
pub(crate) mod prelude;
mod prepared_run;
pub(crate) mod projection_in_memory;
pub(crate) mod projection_store;
mod provider_session_detach;
mod pull_request_watch_sync;
mod queue;
pub(crate) mod reactions;
mod receipts;
#[cfg(test)]
mod recorded;
mod root_scope;
pub(crate) mod scope;
mod service;
mod services;
mod sessions;
pub(crate) mod steer;
pub(crate) mod stop;
mod system_events;
mod thread_archive;
mod thread_auto_settle;
mod thread_create;
mod thread_delete;
mod thread_fork;
mod thread_merge_back;
mod thread_mutation;
mod thread_project_adopt_folder;
mod thread_visit;
mod user_facing;
#[cfg(test)]
pub(crate) mod world;

pub use closure::Unported;
pub use delegated_child::task_runs::{awaits_work, delegated_task_runs};
pub use errors::{CeilingRefusal, OrchestratorError, SettleRefusalReason, SettleRefused};
pub use helpers::{
    OrchestratorV2DispatchResult, output_request_problem, parse_goal_command,
    subagent_result_for_run, thread_has_unfinished_work, thread_issue_keys_equal,
};
pub use ids::OrchestratorIds;
pub use inputs::{DispatchDescendant, StopDescendants};
pub use mode_limit::{dispatch_mode_limit, with_dispatch_mode_limit};
pub use service::{AutoArmLimitRecovery, CancelDelegatedTaskInput, OrchestratorV2, layer};
pub use services::{
    LiveSession, LiveSessions, OrchestratorServices, OutputSchemas, RenderAttachmentIds,
    TaskFolders,
};
pub use user_facing::user_facing_orchestrator_error_message;
