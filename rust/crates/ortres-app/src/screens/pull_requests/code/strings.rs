//! Texts of `PullRequestCodeTab.tsx`, `PullRequestDiffUnavailableState.tsx` and
//! `pullRequestDiffError.ts`, word for word.

pub const DIFF_SCOPE: &str = "Diff scope: {scope}";
pub const ALL_COMMITS: &str = "All commits";
pub const TEST_FILE_HIDDEN: &str = "1 test file hidden";
pub const TEST_FILES_HIDDEN: &str = "{count} test files hidden";
pub const VIEWED_HERE: &str = "viewed in Ortres";
pub const VIEWED_ON_HOST: &str = "viewed";
pub const TICKS_KEPT_HERE: &str = "This host keeps no shared record of which files you have read, so these ticks are kept by this environment. They follow you between the apps connected to it, but the host's own web UI will not show them.";
pub const TICKS_UNREAD: &str =
    "The boxes below are whatever was last read, and empty if nothing has been read yet. {error}";
pub const TICKS_PARTIAL: &str = "This change has more files than the host will report ticks for in one read, so the count is short and some boxes below start empty.";
pub const TICKS_NOT_SAVED: &str = "Could not update viewed files";
pub const VIEWED: &str = "Viewed";
pub const CHANGED: &str = "Changed";
pub const CHANGED_HINT: &str = "This file has been pushed to since you marked it viewed.";
pub const WITHHELD: &str =
    "The host withheld part of this diff: a binary file, or a change too large to inline.";
pub const COMMENT_ON_WHOLE: &str =
    "A comment is anchored to the whole change, so switch to All commits to write one.";
pub const WRAP: &str = "Enable line wrapping";
pub const NO_WRAP: &str = "Disable line wrapping";
pub const STACKED: &str = "Stacked diff view";
pub const SPLIT: &str = "Split diff view";
pub const EXPAND_ALL: &str = "Expand all files";
pub const COLLAPSE_ALL: &str = "Collapse all files";
pub const HIDE_TESTS: &str = "Hide test files";
pub const SHOW_TESTS: &str = "Show test files";
pub const SHOW_TREE: &str = "Show file tree";
pub const HIDE_TREE: &str = "Hide file tree";
pub const LOADING: &str = "Loading {term} diff...";
pub const LOADING_MORE: &str = "Loading more files...";
pub const REST_FAILED: &str = "The rest of this diff could not be loaded.";
pub const RETRY: &str = "Retry";
pub const NO_CHANGES: &str = "This {term} has no file changes.";
pub const NO_CHANGES_IN_COMMIT: &str = "This commit has no file changes.";
pub const NOT_ON_DIFF: &str = "Conversations not on the current diff";
pub const NOT_ON_LOADED_DIFF: &str = "Conversations not on the diff loaded so far";
pub const ADD_TO_REVIEW: &str = "Add to review";
pub const COMMENT_NOW: &str = "Comment now";
pub const SENDING: &str = "Sending…";
pub const UNSURE: &str = "No answer from the host. Checking whether it has this comment…";
pub const COMMENT_POSTED: &str = "Comment posted";
pub const COMMENT_NOT_POSTED: &str = "Comment not posted";
pub const COMMENT_REFUSED: &str = "The host did not take the comment.";
pub const SUBMIT_REVIEW: &str = "Submit review";
pub const DISCARD_ALL: &str = "Discard";
pub const DISCARD_TITLE: &str = "Discard the comments that are not sent?";
pub const DISCARD_NOTE: &str = "They are only on this computer, and cannot be brought back.";
pub const CANCEL: &str = "Cancel";
pub const READING_PULL_REQUEST: &str = "Reading the pull request…";
pub const NOT_IN_PULL_REQUEST: &str = "These lines are not part of the pull request.";
pub const MAY_NOT_COMMENT: &str = "You cannot comment on lines of this pull request.";
pub const POST_TO_PULL_REQUEST: &str = "Post to pull request";
pub const KEPT_AS_PENDING: &str = "{reason} The text is kept with the pull request.";

pub fn not_on_host(count: usize, host: &str) -> String {
    if count == 1 {
        format!("1 comment is not on {host} yet")
    } else {
        format!("{count} comments are not on {host} yet")
    }
}

pub const PENDING: &str = "Pending. Sent when you submit the review";
pub const DISCARD: &str = "Discard this comment";
pub const RATE_LIMIT_TITLE: &str = "{host} rate limit reached";
pub const RATE_LIMIT: &str = "{host} is temporarily limiting requests, so this diff couldn't be loaded. Try again after the limit resets, or view the changes on {host}.";
pub const FAILED_TITLE: &str = "Couldn't load the changes";
pub const FAILED: &str =
    "The environment couldn't load this {term}'s diff. Try again, or view the changes on {host}.";
pub const TRY_AGAIN: &str = "Try again";
pub const OPEN_ON: &str = "Open on {host}";
pub const TECHNICAL_DETAILS: &str = "Technical details";
pub const HIDE_WHITESPACE: &str = "Hide whitespace changes";
pub const SHOW_WHITESPACE: &str = "Show whitespace changes";
pub const COMMENT_NOT_KEPT: &str = "Could not keep the pending comments for the next start";
