//! The words of the banners, as `ProviderStatusBanner.tsx`, `ThreadErrorBanner.tsx`,
//! `UsageLimitRecoveryBanner.tsx`, `ThreadActivityBanners.tsx` and `WorktreeSetupCard.tsx`
//! have them.

pub const OPEN_SETUP: &str = "Open provider setup";
pub const SETUP_PATH: &str = "/settings/providers";
pub const REFRESH: &str = "Refresh";
pub const REFRESHING: &str = "Refreshing...";

pub const DISMISS_ERROR: &str = "Dismiss error";
pub const SWITCH_HARNESS: &str = "Switch harness";
pub const COPY_REQUEST: &str = "Copy request for admin";
pub const REQUEST_COPIED: &str = "Request copied";
pub const REQUEST_COPIED_DETAIL: &str = "Send it to your workspace admin.";
/// `CHATGPT_WORKSPACE_ADMIN_REQUEST`
pub const ADMIN_REQUEST: &str = "I've reached the limit for using my ChatGPT plan in Ortres. Could you increase our workspace's usage limits so I can continue?\n\nGo to admin.openai.com → Workspace → Usage limits. Thank you!";

pub const LIMIT: &str = "Usage limit reached";
pub const CHATGPT_LIMIT: &str = "ChatGPT usage limit reached";
pub const WORKSPACE_LIMIT: &str =
    "You've reached your workspace's limit for using your ChatGPT plan in other apps.";
pub const NO_RESET: &str = "Reset time unavailable; retry manually";
pub const SAVING: &str = "Saving...";
pub const CANCEL_RESUME: &str = "Cancel auto-resume";
pub const RESUME_NOW: &str = "Resume now";
pub const RESUME_AT_RESET: &str = "Resume at reset";
pub const WAKE: &str = "Wake now";
pub const SNOOZE: &str = "Snooze until reset";
pub const RESUME_FAILED: &str = "Could not change auto-resume";
pub const SNOOZE_FAILED: &str = "Could not snooze thread";

pub const STOPPING: &str = "Stopping";
pub const UNRESPONSIVE: &str = "Agent not responding to Stop";
pub const UNRESPONSIVE_DETAIL: &str = "It may be short on memory. Force stop kills its processes.";
pub const FORCE_STOP: &str = "Force stop";
pub const FORCE_STOPPING: &str = "Force stopping...";
pub const FORCE_STOP_FAILED: &str = "Failed to interrupt the current turn.";

pub const GOAL_SET: &str = "Goal set";
pub const RESUME_GOAL: &str = "Resume";
pub const CLEAR_GOAL: &str = "Clear";

pub const SETUP: &str = "Worktree setup";
pub const SETUP_FAILED: &str = "Worktree setup failed";
pub const SETUP_CANCELLED: &str = "Worktree setup cancelled";
pub const SKIPPED: &str = "skipped";
pub const DETAILS: &str = "Details";
pub const OPEN_TERMINAL: &str = "Open terminal";
pub const CANCEL: &str = "Cancel";
pub const OPEN_THREAD: &str = "Open thread";
pub const STOP_WORK: &str = "Stop";
pub const STOPPING_WORK: &str = "Stopping...";
pub const STOP_WORK_FAILED: &str = "Failed to stop background work";
pub const RESTORE_BRANCH: &str = "Restore branch";
pub const RESTORING: &str = "Restoring...";
pub const DISMISS_BRANCH: &str = "Dismiss branch change notice";
pub const SWITCH_FAILED: &str = "Failed to switch checkout";

pub fn branch_changed(branch: &str) -> String {
    format!("Branch changed from {branch}")
}

pub fn branch_detail(branch: &str, current: &str) -> String {
    format!("This thread last ran on {branch}. Sending will continue on {current}.")
}
pub const OPEN_APPROVAL: &str = "Open approval";
pub const OPEN_QUESTION: &str = "Open question";
pub const DISMISS_FALLBACK: &str = "Dismiss fallback model notice";
pub const BACKGROUND_WORK: &str = "Background work";
pub const COMMAND: &str = "Command";
pub const WAITING: &str = "Waiting";
pub const RUNNING: &str = "Running";
pub const OPEN_SUBAGENT: &str = "Open subagent";

pub const THIS_MACHINE: &str = "This machine";
pub const RETRY_NOW: &str = "Retry now";
pub const RECONNECT: &str = "Reconnect";
pub const DISCONNECT: &str = "Disconnect server";
pub const DISCONNECT_FAILED: &str = "Could not disconnect server";

pub fn waits_to_approve(environment: &str) -> String {
    format!("{environment} is waiting to approve this device")
}

pub fn reconnecting(environment: &str) -> String {
    format!("{environment} is reconnecting")
}

pub fn offline(environment: &str) -> String {
    format!("{environment} is offline")
}
