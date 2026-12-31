//! Text of the linked items tab, as in `ThreadPullRequestsPanel.tsx` and
//! `LinkPullRequestDialog.tsx`.

pub const NONE_AVAILABLE: &str = "This thread has no linked items.";
pub const UNAVAILABLE: &str = "Linked items unavailable";
pub const NO_ENVIRONMENT: &str = "The thread's environment is not available.";
pub const EMPTY: &str = "No linked pull requests";
pub const EMPTY_HINT: &str = "Pull requests the agent opens from this thread land here. Link one yourself from a URL or a number.";
pub const LINK_PULL_REQUEST: &str = "Link pull request";
pub const ISSUES: &str = "Issues";
pub const PULL_REQUESTS: &str = "Pull requests";
pub const COUNTS: &str = "{open} open · {linked} linked";
pub const SYNCED: &str = "synced {time}";
pub const WAITING: &str = "Waiting for host state";
pub const WATCHING: &str = "Watching";
pub const ACTIONS: &str = "Actions for #{number}";
pub const COPY_LINK: &str = "Copy link";
pub const OPEN: &str = "Open";
pub const WATCH: &str = "Watch for changes";
pub const STOP_WATCHING: &str = "Stop watching";
pub const UNLINK: &str = "Unlink from thread";
pub const DISMISS: &str = "Dismiss from thread";
pub const UNLINK_FAILED: &str = "Could not unlink the pull request";
pub const WATCH_FAILED: &str = "Could not watch for changes";

pub const DIALOG_HINT: &str = "Attach a pull request to this thread by its URL, or by its number for this thread's repository.";
pub const PLACEHOLDER: &str = "Pull request URL or #42";
pub const EMPTY_REFERENCE: &str = "Paste a pull request URL or enter 123 / #123.";
pub const BAD_REFERENCE: &str = "Use a pull request URL, 123, or #123.";
pub const NO_REPOSITORY: &str =
    "Paste the full pull request URL; this thread has no repository to resolve the number against.";
pub const UNKNOWN_HOST: &str =
    "Paste a full URL; this project's host has no known pull request URL.";
pub const CANCEL: &str = "Cancel";
pub const LINK: &str = "Link";
pub const LINKING: &str = "Linking...";
