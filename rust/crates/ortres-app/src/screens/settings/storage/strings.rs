//! Settings → Storage / Maintenance copy, verbatim from the web settings components.

pub const AGENT_HISTORY: &str = "Agent history";
pub const AGENT_HISTORY_IMPORT: &str = "Read external agent history";
pub const AGENT_HISTORY_DESCRIPTION: &str = "Read Claude Code, Codex, and Pi transcripts on this machine to offer projects and threads to import. When off, Ortres only manages threads created here.";
pub const UPDATES: &str = "Updates";
pub const CHECK_PROVIDER_VERSIONS: &str = "Check provider versions";
pub const PROVIDER_CHECKS_DESCRIPTION: &str = "Check installed provider CLIs for newer available versions and fetch model catalog updates. When off, new models may not appear.";
pub const RESET_PROVIDER_CHECKS: &str = "Reset provider update checks to default";
pub const CONTINUE_THREADS: &str = "Automatically resume interrupted threads after an update, crash, or machine restart on the selected environments.";
pub const CLEANUP: &str = "Cleanup";
pub const DELETE_NOW: &str = "Delete now";
pub const DELETE_NOW_DESCRIPTION: &str =
    "Delete now removes worktrees that no session owns and have no local changes.";
pub const DELETING: &str = "Deleting…";
pub const LAST_RUN: &str = "Last run";
pub const CLEANUP_NOT_RUN: &str = "Cleanup hasn't run yet.";
pub const LOADING_LAST_RUN: &str = "Loading last run…";
pub const COULD_NOT_LOAD_LAST_RUN: &str = "Could not load the last run.";
pub const NOTHING_NEEDED_CLEANUP: &str = "Nothing needed cleanup.";
pub const DATABASE: &str = "Database";
pub const RECLAIM_DATABASE_SPACE: &str = "Reclaim freed database space";
pub const DATABASE_HOLD_SPACE: &str = "These databases still hold space freed by history cleanup.";
pub const COPY_COMMAND: &str = "Copy command";
pub const RESTART_AND_RECLAIM: &str = "Restart and reclaim";
pub const RESTARTING: &str = "Restarting…";
pub const CANCEL: &str = "Cancel";
pub const NOT_SAVED: &str = "Could not save the setting";
pub const CLEANUP_FAILED: &str = "Could not delete";
pub const RECLAIM_NOT_STARTED: &str = "Could not reclaim space on {environment}";
pub const RESET_CONTINUE_THREADS: &str = "Reset continue threads after restarts to default";
pub const CONTINUE_THREADS_TITLE: &str = "Continue threads after restarts";
pub const BACKGROUND_ACTIVITY: &str = "Background activity";
pub const BACKGROUND_ACTIVITY_PROFILE: &str = "Background activity profile";
pub const RESET_BACKGROUND_ACTIVITY: &str = "Reset background activity to default";
pub const BALANCED: &str = "Balanced";
pub const PERFORMANCE: &str = "Performance";
pub const BATTERY_SAVER: &str = "Battery saver";
pub const ADVANCED: &str = "Advanced";
pub const BALANCED_DESCRIPTION: &str =
    "Pauses probes for idle clients, locked hosts, or low power mode.";
pub const PERFORMANCE_DESCRIPTION: &str =
    "Allows scoped background probes while any subscribed client remains connected.";
pub const BATTERY_SAVER_DESCRIPTION: &str =
    "Also pauses background probes when the host or client is on battery.";
pub const CUSTOM_INTERVALS: &str = "Uses custom intervals. Shared policy: {profile}.";
pub const KEEP_AWAKE: &str = "Keep awake while agents work";
pub const KEEP_AWAKE_DESCRIPTION: &str = "Stop the computer from going to sleep while agents are working, and let it sleep once they finish. Closing a laptop lid still puts it to sleep.";
pub const RESET_KEEP_AWAKE: &str = "Reset keep awake while agents work to default";
pub const ARTIFACTS_AND_LOGS: &str = "Artifacts and logs";
pub const OLD_ARTIFACTS: &str = "Delete old browser artifacts";
pub const OLD_ARTIFACTS_DESCRIPTION: &str =
    "Delete saved browser captures after this many days. Older capture links will no longer open.";
pub const OLD_LOGS: &str = "Delete old rotated logs";
pub const OLD_LOGS_DESCRIPTION: &str =
    "Delete inactive rotated log files after this many days. Current logs are kept.";
pub const DAYS: &str = "days";
pub const OFF: &str = "Off";
pub const CREATION: &str = "Creation";
pub const WORKTREE_LOCATION: &str = "Worktree location";
pub const WORKTREE_LOCATION_DESCRIPTION: &str = "Folder where new worktrees are created, on any drive, such as D:\\worktrees or ~/worktrees. Existing worktrees stay where they are. Leave empty to use the T3 home folder.";
pub const DEFAULT: &str = "Default";
pub const RESET_WORKTREE_LOCATION: &str = "Reset worktree location to default";
pub const ON_DELETE: &str = "Delete worktrees with deleted threads";
pub const ON_DELETE_DESCRIPTION: &str = "Remove unused worktrees when active or archived threads are deleted. Worktrees with local changes are kept.";
pub const ON_MERGE: &str = "Delete merged worktrees";
pub const ON_MERGE_DESCRIPTION: &str = "Remove worktrees whose pull request is merged and whose commits are included in the default branch.";
pub const INACTIVE: &str = "Delete inactive worktrees";
pub const INACTIVE_DESCRIPTION: &str = "Remove worktrees after their threads have been inactive for this many days. Branches and thread history are kept.";
pub const SETTLED: &str = "Delete settled worktrees";
pub const SETTLED_DESCRIPTION: &str = "Remove worktrees this many days after their thread settles. Set 0 days to remove them at the next cleanup. Branches and thread history are kept.";
pub const UNCHANGED: &str = "Delete unchanged worktrees";
pub const UNCHANGED_DESCRIPTION: &str =
    "Remove worktrees with no commits beyond the default branch.";
pub const KEEP_WHEN: &str = "Keep worktrees with local changes";
pub const ANY_LOCAL_FILES: &str = "Any local files";
pub const UNCOMMITTED_CHANGES: &str = "Uncommitted changes";
pub const TRACKED_CHANGES: &str = "Edited tracked files";
pub const ANY_LOCAL_FILES_DESCRIPTION: &str = "Includes ignored files, except node_modules.";
pub const UNCOMMITTED_CHANGES_DESCRIPTION: &str =
    "Keeps edits and untracked files. Deletes ignored files, including .env.";
pub const TRACKED_CHANGES_DESCRIPTION: &str =
    "Deletes untracked and ignored files, including .env.";
pub const REMOVED_KEPT: &str = "{removed} removed, {kept} kept";
pub const REMOVED_KEPT_FAILED: &str = "{removed} removed, {kept} kept, {failed} failed";
pub const LAST_RUN_AT: &str = "Last run {when}. {bytes} recovered.";
pub const ROTATED_LOGS: &str = "Rotated logs";
pub const BROWSER_ARTIFACTS: &str = "Browser artifacts";
pub const WORKTREES: &str = "Worktrees";
pub const MACHINE: &str = "Machine";
pub const PROJECT: &str = "Project";
pub const FOLDER: &str = "Folder";
pub const THREAD: &str = "Thread";
pub const AMOUNT_ON: &str = "{amount} on {environment}";
pub const RECLAIM: &str = "Reclaim";
pub const DISMISS: &str = "Dismiss";
pub const RECLAIM_OFFLINE: &str =
    "Restarts Ortres there. It will be offline for about {minutes} min.";
pub const RECLAIM_FAILED: &str = "The last attempt failed: {reason}";
pub const RECLAIM_TITLE: &str = "Reclaim {amount} on {environment}?";
pub const RECLAIM_BODY: &str = "Ortres on {environment} stops, rebuilds its database, and starts again. It will be offline for about {minutes} min. Running agents stop when it restarts.";
pub const RUN_COMMAND: &str = "These databases still hold space freed by history cleanup. Run the command on each machine to reclaim it. It restarts the background service. Quit the desktop app first if it hosts the environment.";
pub const DIAGNOSTICS: &str = "Diagnostics";
pub const DIAGNOSTICS_DESCRIPTION: &str =
    "Inspect processes, resource use, and logs on this environment.";
pub const VIEW_DIAGNOSTICS: &str = "View diagnostics";
pub const MORE_RESULTS: &str = "{environment}: {count} more results.";
