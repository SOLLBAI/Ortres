//! Copy of the checks and the actions (`PullRequestDetailActions.tsx`,
//! `PullRequestActionsMenu.tsx`, `PullRequestChecksPopover.tsx`, `PullRequestStackMenu.tsx`).

pub const CHECKS_PASSED: &str = "All checks have passed";
pub const CHECKS_FAILED: &str = "Some checks were not successful";
pub const CHECKS_PENDING: &str = "Some checks haven't completed yet";
pub const NO_CHECKS_REPORTED: &str = "No checks reported";
pub const NO_CHECKS: &str = "No checks reported.";
pub const ALL_PASSED: &str = "All checks passed";
pub const CHECKS_SUMMARY: &str = "Checks: {summary}";
pub const DETAILS: &str = "Details";
pub const IN_PROGRESS: &str = "In progress";
pub const RUNNING: &str = "Running";
pub const AWAITING_ACTION: &str = "Awaiting action";
pub const AWAITING_APPROVAL: &str = "Awaiting approval";
pub const PASSED: &str = "Passed";
pub const FAILED: &str = "Failed";
pub const CANCELLED: &str = "Cancelled";
pub const SKIPPED: &str = "Skipped";
pub const NEUTRAL: &str = "Neutral";
pub const APPROVE_WORKFLOWS: &str = "Approve workflows to run";
pub const APPROVING: &str = "Approving...";
pub const CONFIRM_APPROVE: &str = "Confirm approve?";

pub const CONFLICTS_WITH: &str = "Conflicts with {base}";
pub const READY: &str = "Ready for review";
pub const TO_DRAFT: &str = "Convert to draft";
pub const MERGE_METHOD: &str = "How to merge";
pub const MERGE_NOW: &str = "Merge now";
pub const RESOLVE_THREADS: &str = "Resolve all threads before merging";
pub const CONFIRM_MERGE: &str = "Confirm merge?";
pub const CONFIRM_AUTO_MERGE: &str = "Confirm auto-merge?";
pub const CONFIRM_CLOSE: &str = "Confirm close?";
pub const CONFIRM_REVERT: &str = "Confirm revert?";
pub const MERGING: &str = "Merging...";
pub const ENABLING: &str = "Enabling...";
pub const AUTO_MERGE: &str = "Auto-merge";
pub const AUTO_MERGE_HINT: &str =
    "{label}: the host will merge this on its own once its requirements are met";
pub const ENABLE_AUTO_MERGE: &str = "Enable auto-merge";
pub const DISABLE_AUTO_MERGE: &str = "Disable auto-merge";
pub const CHECKING_STACK: &str = "Checking stack membership…";
pub const STACK_UNKNOWN: &str = "Couldn't check stack membership";
pub const RETRY_STACK: &str = "Retry stack lookup";

pub const MORE_ACTIONS: &str = "More {term} actions";
pub const REFRESHING: &str = "Refreshing {term}";
pub const REFRESH: &str = "Refresh";
pub const WRITE_GUIDE: &str = "Write guide";
pub const REWRITE_GUIDE: &str = "Rewrite guide";
pub const WRITING_GUIDE: &str = "Writing guide...";
pub const MAINTAINER_EDITS: &str = "Allow edits from maintainers";
pub const MAINTAINER_EDITS_HINT: &str = "Maintainers can push to this branch. If your fork has workflows, this can also give access to its secrets.";
pub const MAINTAINER_EDITS_NOT_SAVED: &str = "Could not save maintainer access";
pub const TRY_AGAIN: &str = "Try again.";
pub const COPY_LINK: &str = "Copy link";
pub const COPY_NUMBER: &str = "Copy {term} number";
pub const CLOSE: &str = "Close {term}";
pub const REOPEN: &str = "Reopen {term}";
pub const REVERT: &str = "Revert changes";
pub const DELETE_BRANCH: &str = "Delete branch";
pub const DELETING_BRANCH: &str = "Deleting branch...";
pub const DELETE_BRANCH_TITLE: &str = "Delete branch {branch}?";
pub const DELETE_BRANCH_HINT: &str =
    "This deletes {branch} from {repository}. Local branches and worktrees are not changed.";
pub const CANCEL: &str = "Cancel";
pub const REVERT_OPENED: &str = "Revert {term} opened";
pub const BRANCH_DELETED: &str = "Branch deleted";

pub const STACK_LABEL: &str = "Stack {number}, layer {position} of {size}";
pub const STACK_HINT: &str = "View stack #{number}, layer {position} of {size}";
pub const STACK_TITLE: &str = "Stack #{number}";
pub const RETRY_STACK_REFRESH: &str = "Retry stack refresh";
pub const MERGE_STACK: &str = "Merge stack";
pub const AUTO_MERGE_STACK: &str = "Auto-merge stack";
pub const CANCEL_STACK_AUTO_MERGE: &str = "Cancel stack auto-merge";
pub const REBASE_STACK: &str = "Rebase stack";
pub const STACK_NOT_READY: &str = "Every layer being merged must be open and ready for review.";
pub const CHECKING_STACK_HOST: &str = "Checking the stack with the host…";
pub const MERGE_THROUGH: &str = "Merge stack through #{number} into {base} ({requests})";
pub const MERGE_STACK_TITLE: &str = "Merge {requests}?";
pub const AUTO_MERGE_STACK_TITLE: &str = "Auto-merge {requests}?";
pub const REBASE_STACK_TITLE: &str = "Rebase {requests}?";
pub const MERGE_STACK_TEXT: &str = "Merge #{number} and its unmerged layers below into {base} using {method}. {host} checks their rules before merging or queueing them and rebases the remaining stack after merging.";
pub const AUTO_MERGE_STACK_TEXT: &str = "Merge #{number} and its unmerged layers below into {base} using {method} once every one of them meets the requirements on {host}. This may happen immediately.";
pub const REBASE_STACK_TEXT: &str = "Rebase the remote branches from bottom to top onto {base}. This rewrites branch history and may restart checks. If a layer fails, earlier updates remain.";
pub const MERGING_STACK: &str = "Merging stack...";
pub const ENABLING_STACK: &str = "Enabling stack auto-merge...";
pub const REBASING_STACK: &str = "Rebasing stack...";
pub const STACK_NOT_MERGED: &str = "Could not merge the stack";
pub const STACK_NOT_ENABLED: &str = "Could not enable stack auto-merge";
pub const STACK_NOT_REBASED: &str = "Could not rebase the stack";
pub const STACK_NOT_CANCELLED: &str = "Could not cancel stack auto-merge";
pub const STACK_MERGED: &str = "Stack merge request completed";
pub const STACK_MERGED_TEXT: &str = "{host} merged the stack or added it to its merge queue.";
pub const STACK_ENABLED: &str = "Stack auto-merge enabled";
pub const STACK_ENABLED_TEXT: &str =
    "{host} merges the stack through #{number} once its requirements are met.";
pub const STACK_REBASED: &str = "Stack rebased";
pub const STACK_REBASE_REFUSED: &str =
    "The host refused the rebase. A rebase stops at the first commit that does not apply cleanly.";
pub const STACK_CANCEL_REFUSED: &str =
    "The host refused to cancel auto-merge. Refresh and try again.";

pub fn merge_method(method: &str) -> &'static str {
    match method {
        "squash" => "Squash and merge",
        "rebase" => "Rebase and merge",
        "fast-forward" => "Fast-forward merge",
        _ => "Merge",
    }
}

pub fn auto_merge(method: Option<&str>) -> &'static str {
    match method {
        Some("merge") => "Auto-merge (merge)",
        Some("squash") => "Auto-merge (squash and merge)",
        Some("rebase") => "Auto-merge (rebase and merge)",
        Some("fast-forward") => "Auto-merge (fast-forward merge)",
        _ => AUTO_MERGE,
    }
}

const MERGE_REFUSED: &str = "The host refused the merge. Check that you have write access, that the checks it requires have passed, and that the branch is not conflicting.";
const WRITE_ACCESS: &str =
    "The host refused it. Check that you have write access to this repository.";

/// The title of a failed action and what to check, where the host gave no reason.
pub fn action_failure(action: &str, term: &str, rebase: bool) -> (String, String) {
    let (title, hint) = match action {
        "merge" => ("Could not merge this {term}", MERGE_REFUSED),
        "ready" => ("Could not mark this ready for review", WRITE_ACCESS),
        "draft" => ("Could not convert this to a draft", WRITE_ACCESS),
        "close" => (
            "Could not close this {term}",
            "The host refused it. Check that you have write access, or that you opened it.",
        ),
        "reopen" => (
            "Could not reopen this {term}",
            "The host refused it. Check that you have write access, and that the branch still exists.",
        ),
        "update-branch" if rebase => (
            "Could not update this branch",
            "The host refused it. A rebase stops at the first commit that does not apply cleanly; updating with a merge commit may still work.",
        ),
        "update-branch" => (
            "Could not update this branch",
            "The host refused it. Check that you have write access to the branch (a fork branch also needs its author to allow edits from maintainers), and that it does not conflict with the base.",
        ),
        "enable-auto-merge" => (
            "Could not turn on auto-merge",
            "The host refused it. Check that this repository allows auto-merge, that you have write access, and that there is something left for it to wait on.",
        ),
        "disable-auto-merge" => (
            "Could not turn off auto-merge",
            "The host refused it. Check that you have write access, and that the merge has not already happened.",
        ),
        "revert" => (
            "Could not open a revert {term}",
            "The host refused it. Check that you have write access and that this {term} was merged on the host.",
        ),
        "delete-branch" => (
            "Could not delete this branch",
            "The host refused it. Check that you have write access to the source repository and that the branch has not moved since this page loaded.",
        ),
        _ => (
            "Could not approve workflows",
            "The host refused it. Check that you have Actions write access and that these workflow runs are still awaiting approval.",
        ),
    };
    (title.replace("{term}", term), hint.replace("{term}", term))
}
pub const ASK_A_QUESTION: &str = "Ask a question";
pub const EXPLAIN_THIS: &str = "Explain this {term}";
