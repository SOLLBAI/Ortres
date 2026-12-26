//! Delegating a task, here or in a linked environment.

mod background_subagent;
mod remote_stop_owed;
mod remote_task_complete;
mod remote_task_request;
mod remote_task_stop;
#[cfg(test)]
mod remote_tests;
mod subagent_followup;
mod task_records;
mod task_request;
#[cfg(test)]
pub(crate) mod tasks;
