//! Workflow list/editor copy, verbatim from the web workflow components.

pub const WORKFLOWS: &str = "Workflows";
pub const WORKFLOWS_BREADCRUMB: &str = "Workflows breadcrumb";
pub const ENVIRONMENT: &str = "Environment";
pub const COPY_PATH: &str = "Copy path";
pub const LOADING_EDITOR: &str = "Loading the editor…";
pub const WORKFLOWS_OFF: &str = "Workflows are off";
pub const NO_ENVIRONMENT_CONNECTED: &str = "No environment connected";
pub const CONNECT_ENVIRONMENT: &str = "Connect an environment to see its workflow runs.";

pub const NEEDS_YOU: &str = "Needs you";
pub const RUNNING: &str = "Running";
pub const ALL: &str = "All";
pub const NOTHING_WAITS: &str = "Nothing waits on you.";
pub const NOTHING_RUNNING: &str = "Nothing is running.";
pub const NO_RUNS_YET: &str = "No runs yet.";
pub const COULD_NOT_LOAD_RUNS: &str = "Could not load workflow runs";
pub const LOADING_RUNS: &str = "Loading workflow runs…";
pub const OPEN_THE_FILE: &str = "Open the file";
pub const RUN_NOT_HERE: &str = "This run is not here";
pub const NO_RUNS_TITLE: &str = "No workflow runs yet";
pub const OTHER: &str = "Other";
pub const WHICH_RUNS: &str = "Which runs";
pub const WORKFLOW_PICKER: &str = "Workflow";
pub const ALL_WORKFLOWS: &str = "All workflows";
pub const ALL_KINDS: &str = "All kinds";
pub const KIND_OF_QUESTION: &str = "Kind of question";
pub const WORKFLOW_RUNS: &str = "Workflow runs";
pub const NOT_RUN_YET: &str = "Has not run yet.";
pub const NO_QUESTIONS: &str = "No questions of this kind wait on you.";
pub const HIDE_SKIPPED: &str = "Hide skipped";
pub const SHOW_SKIPPED: &str = "Show {count} skipped";
pub const LEAVE_WITHOUT_SAVING: &str = "Leave without saving? Your changes to this file are lost.";
pub const NOT_CONNECTED: &str = "Not connected";
pub const CHECKING: &str = "Checking…";
pub const UNSAVED_CHANGES: &str = "Unsaved changes";
pub const SAVED_AND_RUNNING: &str = "Saved and running";
pub const READ_ONLY: &str = "Read-only";
pub const FILE_CHANGED_DISK: &str =
    "The file changed on disk while you were editing. Saving replaces that change.";
pub const LOAD_FILE_DROP_CHANGES: &str = "Load the file and drop my changes";
pub const FILE_DOES_NOT_LOAD: &str =
    "The file on disk does not load. The last version that did keeps running.";
pub const SAVED_NOT_RUNNING: &str = "Saved, but it does not run yet.";
pub const NOT_SAVED: &str = "Not saved. Nothing changed on the server.";
pub const COULD_NOT_SAVE: &str = "Could not save";
pub const COULD_NOT_READ_FILES: &str = "Could not read the workflow files";
pub const LOADING_FILES: &str = "Loading the workflow files…";
pub const DELETE_FILE: &str = "Delete {file}? The workflows it defines can no longer be started.";
pub const NOT_CONNECTED_KEEP_WRITING: &str =
    "{name} is not connected. What you write here stays, and saves once it is back.";
pub const DELETED_NOT_CAUGHT_UP: &str = "Deleted, but what runs has not caught up yet.";
pub const NOT_DELETED: &str = "Not deleted. Nothing changed on the server.";
pub const FILES_DO_NOT_FIT: &str =
    "These files do not fit together. What ran before keeps running.";
pub const NEW_FILE: &str = "New file";
pub const FILE_NAME: &str = "File name";
pub const DEFINES_NO_WORKFLOWS: &str = "Defines no workflows";
pub const DOES_NOT_LOAD: &str = "Does not load";
pub const OPEN: &str = "Open";
pub const SEARCH_RUNS: &str = "Search workflow runs";
pub const SEARCH_RUNS_PLACEHOLDER: &str = "Search runs, workflows, or questions";
pub const NO_MATCHING_RUNS: &str = "No runs match this search";
pub const NO_QUESTIONS_TITLE: &str = "Nothing waits on you";
pub const NO_RUNNING_TITLE: &str = "Nothing is running";
pub const SAVE: &str = "Save";
pub const RETRY: &str = "Retry";
pub const CANCEL: &str = "Cancel";
pub const DELETE: &str = "Delete";

pub const NEW_WORKFLOW_FILE: &str = "New workflow file";
pub const ERROR: &str = "An error occurred.";
pub const A_FILE_HAS_A_PROBLEM: &str = "A workflow file has a problem.";
pub const LAST_VERSION_RUNS: &str = "The last version that did keeps running.";
pub const NO_RUN_WITH_THAT_LINK: &str = "This environment has no run with that link.";
pub const BACK_TO_THE_RUNS: &str = "Back to the runs";
pub const WORKFLOW_TIES: &str = "A workflow ties agents, code, schedules and questions to you into one run that survives restarts. Write one under Definitions, or ask an agent to.";
pub const DEFINITIONS: &str = "Definitions";
pub const READ_THE_GUIDE: &str = "Read the guide";
pub const GUIDE_URL: &str = "https://github.com/SOLLBAI/Ortres/blob/main/docs/user/workflows.md";
pub const TURN_THEM_ON: &str = "Turn them on for this server in";
pub const SETTINGS_LABS: &str = "Settings → Labs";
pub const SETTINGS_LABS_PATH: &str = "/settings/labs";
pub const ALL_COUNT_WORKFLOWS: &str = "All {count} workflows";
pub const EVERY_FILE_IN: &str =
    "Every file in {directory} defines workflows. A change to one is picked up without a restart.";
pub const NO_WORKFLOWS_YET: &str =
    "No workflows yet. Make the first file here, or ask an agent to write one in that folder.";
pub const CREATE: &str = "Create";
pub const LINE: &str = "Line {line}:";
pub const CONFIRM: &str = "Confirm";
pub const NEW_FILE_TEMPLATE: &str = r#"const { workflow, step, agent, ask, stop } = T3;

workflow(
  "my-workflow",
  { version: 1, payload: Schema.Struct({}) },
  Effect.fn(function* () {
    // yield* agent("first", { project: "/path/to/project", brief: "What to do." });
  }),
);
"#;
pub const FILE_NAME_PLACEHOLDER: &str = "release.ts";
pub const BESIDE_THE_RUN: &str = "Beside the run";
