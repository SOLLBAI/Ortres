//! Stopping a turn, a thread or a subagent, and what a stop leaves behind.

mod background_work_settle;
pub(crate) mod cancel_idle_orphans;
pub(crate) mod end_native_subagent_trees;
pub(crate) mod hold_stopped_thread;
mod interrupt_unresponsive;
pub(crate) mod mark_stopped_run;
mod run_interrupt;
mod run_interrupt_reason;
pub(crate) mod settle_background_work;
pub(crate) mod settle_interrupted_run;
pub(crate) mod stop_run_for_queued_command;
mod subagent_stop;
mod thread_stop;
pub(crate) mod write_app_owned_task;
