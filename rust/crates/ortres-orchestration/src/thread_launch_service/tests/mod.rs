#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

// The cases at 389, 460 and 552 of `ThreadLaunchService.test.ts` go through `ScheduledTasks`, which
// has no Rust port.
mod branch_name;
mod cancel;
mod claim;
mod endings;
mod fixture;
mod intake;
mod managed_folders;
mod messages;
mod prepared_run;
mod replay;
mod setup;
mod task_folder;
mod worktree_base;
