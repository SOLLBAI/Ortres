//! The words of the worktree dialogs, as the web app has them.

pub const PARALLEL: &str = "Parallel worktrees";
pub const ABOUT: &str = "Each task starts its own thread in a new worktree of {project}, so agents edit separate checkouts and commit on separate branches.";
pub const TASKS: &str = "Tasks, one per line";
pub const TASKS_EXAMPLE: &str =
    "Add keyboard shortcuts\nFix the flaky login test\nRewrite the settings copy";
pub const AGENT_SPLITS: &str = "Let an agent split this brief and start the workers";
pub const ONE_COORDINATOR: &str = "One coordinator starts workers, each in its own worktree.";
pub const ONE_TASK: &str = "1 task starts 1 worktree on {branch}.";
pub const MANY_TASKS: &str = "{count} tasks start {count} worktrees on {branch}.";
pub const NONE_STARTED: &str = "Could not start any worktree session.";
pub const ADD_A_TASK: &str = "Add at least one task.";
pub const STARTED: &str = "Started {count} worktree sessions";
pub const STARTED_SOME: &str = "Started {started} of {total} worktree sessions";
pub const COORDINATOR_TITLE: &str = "Parallel: {project}";
pub const CANCEL: &str = "Cancel";
pub const START_COORDINATOR: &str = "Start coordinator";
pub const START_ONE: &str = "Start worktree";
pub const START_MANY: &str = "Start {count} worktrees";

/// `COORDINATOR_PROMPT`, which the agent reads.
pub const COORDINATOR_PROMPT: &str = r#"Split this feature into independent tasks that can run in parallel.
For each task, call delegate_task with isolation: "worktree" so the worker gets its own checkout and branch, and keep tasks scoped to the fewest shared files possible.
Report each worker task id and branch once they are running.

Feature:
{brief}"#;

pub const REPOSITORIES: &str = "Repositories";
pub const CHOOSE_REPOSITORIES: &str = "Choose repositories";
pub const NO_REPOSITORIES: &str = "No repositories";
pub const ALL_REPOSITORIES: &str = "All repositories";
pub const ONE_REPOSITORY: &str = "1 repository";
pub const SOME_REPOSITORIES: &str = "{count} repositories";
pub const IN_NEW_WORKTREE: &str = "Repositories in the new worktree: {selection}";
pub const FILTER: &str = "Filter repositories";
pub const CHOOSE_FIRST: &str = "Choose the repositories this thread works on";
pub const EACH_ITS_OWN: &str = "Each gets its own worktree on the thread's branch";
pub const NO_MATCH: &str = "No repositories match";
pub const START_FROM: &str = "Start from this branch where a repository has it";
pub const DEFAULT_BRANCHES: &str = "Each repository's default branch";
pub const BASE_BRANCH: &str = "Base branch";
pub const SELECT_ALL: &str = "Select all";
pub const SELECT_NONE: &str = "Select none";
pub const FROM_OWN_DEFAULT: &str = "Each repository starts from its own default branch";
pub const FROM_BRANCH: &str = "Repositories start from {branch} where they have it";
