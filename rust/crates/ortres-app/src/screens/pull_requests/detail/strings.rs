//! Copy of the pull request page (`apps/web/src/components/pullRequest/PullRequestDetailPanel.tsx`,
//! `PullRequestSummaryTab.tsx` and the parts they use). `{term}` is the host's own word.

pub const PULL_REQUEST: &str = "pull request";
pub const MERGE_REQUEST: &str = "merge request";
pub const PULL_REQUEST_TITLE: &str = "Pull request";
pub const MERGE_REQUEST_TITLE: &str = "Merge request";
pub const PR: &str = "PR";
pub const MR: &str = "MR";

pub const JUST_NOW: &str = "just now";
pub const UPDATED: &str = "updated";
pub const PRIVATE: &str = "Private";
pub const RETRY: &str = "Retry";
pub const RETRY_STACK_LOOKUP: &str = "Retry stack lookup";
pub const NOT_CONNECTED: &str = "Not connected to a server";
pub const COULD_NOT_LOAD: &str = "Could not load pull requests";
pub const NOT_FOUND: &str = "{term} #{number} not found";
pub const NOT_FOUND_HINT: &str =
    "It may be an issue rather than a {term}, or this account can't see it.";
pub const OPEN_REPOSITORY: &str = "Open {repository} repository";
pub const OPEN_NUMBER_ON_HOST: &str = "Open {term} #{number} on host";
pub const OPEN_PROFILE: &str = "Open {login}'s profile";

pub const EDIT_TITLE: &str = "Edit title";
pub const TITLE: &str = "{term} title";
pub const CANCEL: &str = "Cancel";
pub const SAVE: &str = "Save";
pub const SAVING: &str = "Saving...";
pub const TITLE_NOT_SAVED: &str = "The title could not be saved";
pub const TITLE_REFUSED: &str = "The host refused the new title.";
pub const COPY_CHECKOUT_COMMAND: &str = "Copy checkout command";
pub const CHECKOUT_COMMAND_COPIED: &str = "Checkout command copied";
pub const COPY_BRANCH: &str = "Copy {term} branch";
pub const BRANCH_COPIED: &str = "Branch name copied";
pub const COPIED: &str = "Copied";

pub const NEW_COMMITS: &str = "New commits were pushed. A merge or review still applies to {sha}.";
pub const LOAD_NEW_COMMITS: &str = "Load new commits";

pub const TAB_SUMMARY: &str = "Summary";
pub const TAB_GUIDE: &str = "Guide";
pub const TAB_TIMELINE: &str = "Timeline";
pub const TAB_CODE: &str = "Code";
pub const TABS: &str = "Pull request tabs";

pub const OPEN: &str = "Open";
pub const DRAFT: &str = "Draft";
pub const CLOSED: &str = "Closed";
pub const MERGED: &str = "Merged";

pub const REVIEWERS: &str = "Reviewers";
pub const LABELS: &str = "Labels";
pub const NONE: &str = "None";
pub const DESCRIPTION: &str = "Description";
pub const EDIT_DESCRIPTION: &str = "Edit description";
pub const DESCRIPTION_LABEL: &str = "{term} description";
pub const DESCRIBE: &str = "Describe this {term}";
pub const NO_DESCRIPTION: &str = "_No description provided._";
pub const DESCRIPTION_NOT_SAVED: &str = "Could not save the description";
pub const CHECKS: &str = "Checks";
pub const CHECKS_OUT_OF_DATE: &str = "Check details are out of date.";
pub const COMMENTS: &str = "Comments ({count})";
pub const FILTER_COMMENTS: &str = "Filter comments";
pub const FILTER: &str = "Filter";
pub const SHOW: &str = "Show";
pub const BOT_COMMENTS: &str = "Bot comments";
pub const RESOLVED_OR_DISMISSED: &str = "Resolved or dismissed";
pub const NEWEST_FIRST: &str = "Newest first";
pub const OLDEST_FIRST: &str = "Oldest first";
pub const SHOW_OLDEST_COMMENTS: &str = "Show oldest comments first";
pub const SHOW_NEWEST_COMMENTS: &str = "Show newest comments first";
pub const SHOW_OLDEST_ACTIVITY: &str = "Show oldest activity first";
pub const SHOW_NEWEST_ACTIVITY: &str = "Show newest activity first";
pub const NO_COMMENTS: &str = "No comments yet.";
pub const ONLY_COMMENT_HIDDEN: &str = "The only comment is hidden by the filter.";
pub const ALL_COMMENTS_HIDDEN: &str = "All {count} comments are hidden by the filter.";
pub const PARTIALLY_LOADED_ONE: &str = "This conversation is only partially loaded. {count} comment is loaded; open it on the host to read the rest.";
pub const PARTIALLY_LOADED: &str = "This conversation is only partially loaded. {count} comments are loaded; open it on the host to read the rest.";
pub const SHOW_ONLY_RECENT: &str = "Show only {count} recent conversations";
pub const ACTIVITY_NOT_LOADED: &str = "Could not load {term} activity";
pub const LOADING: &str = "Loading";
pub const COMMENTS_UNAVAILABLE: &str = "Comments unavailable";
pub const COMMITS_UNAVAILABLE: &str = "Commits unavailable";
pub const BEHIND_BASE: &str = "This branch is out-of-date with {base}.";
pub const BEHIND_BASE_BY: &str = "This branch is out-of-date with {base} by {commits}.";
pub const CLEANLY_MERGED: &str = "Changes can be cleanly merged.";
pub const UPDATE_BRANCH: &str = "Update branch";
pub const UPDATE_WITH_REBASE: &str = "Update with rebase";
pub const STACKED_ON: &str = "Stacked on {base}";
pub const RECEIVES_CHANGES: &str = "receives changes from";
pub const OPEN_ON_HOST: &str = "Open on host";
pub const OPEN_ON: &str = "Open on {host}";
pub const RESOLVE_CONFLICTS: &str = "Resolve conflicts";
pub const WAITING_FOR_APPROVAL: &str = "Waiting for approval";
pub const CHECK_OUT: &str = "Check out";
pub const IN_A_WORKTREE: &str = "In a separate worktree";
pub const IN_THIS_REPOSITORY: &str = "In this repository";
