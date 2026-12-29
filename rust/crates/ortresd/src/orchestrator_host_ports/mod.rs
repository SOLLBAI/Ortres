//! More of what the orchestrator asks of the server around it, over the services that already run
//! in ortresd. `orchestrator_runtime` puts them together.

pub mod background;
pub mod host_events;
pub mod launch;
pub mod launch_git;
mod launch_task_folders;
#[cfg(test)]
mod launch_testkit;
pub mod reactors;
pub mod reads;
pub mod settings;
mod source_control;
pub mod workspace;
