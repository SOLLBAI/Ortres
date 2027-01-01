//! Verbatim copy from `apps/web/src/components/issue/IssuesPage.tsx`,
//! `IssueListFilterPickers.tsx` and `AssignedToFilter.tsx`.

pub const OPEN: &str = "Open";
pub const CLOSED: &str = "Closed";
pub const ALL: &str = "All";
pub const EVERYONE: &str = "Everyone";
pub const OPENED_BY_ME: &str = "Opened by me";
pub const MENTIONING_ME: &str = "Mentioning me";
pub const ASSIGNED_TO_ME: &str = "Assigned to me";
pub const NONE_ASSIGNED: &str = "No open issue is assigned to you.";
pub const NONE_AUTHORED: &str = "You have opened no issue that is still open.";
pub const NONE_MENTIONED: &str = "No open issue mentions you.";
pub const RECENTLY_UPDATED: &str = "Recently updated";
pub const NEWEST: &str = "Newest";
pub const NEXT_PAGE_FAILED: &str = "The next page failed.";
pub const ISSUES_UNAVAILABLE: &str = "Issues unavailable";
pub const ISSUES_UNAVAILABLE_DETAIL: &str =
    "Update this environment's Ortres server to browse issues.";

pub const EVERY_PROJECT_HIDDEN: &str = "Every project is hidden";
pub const SHOW_ALL_PROJECTS: &str = "Show all projects";
pub const NO_TRACKERS: &str = "No trackers to read";
pub const NO_TRACKERS_DETAIL: &str = "Add a project whose remote is on a supported tracker.";
pub const RETRY: &str = "Retry";
pub const TRACKER_CANNOT_BE_READ: &str = "This tracker cannot be read right now.";
pub const NOTHING_MATCHES: &str = "Nothing matches that.";
pub const NO_ISSUES_MATCH_FILTERS: &str = "No issues match these filters.";
pub const NO_OPEN_ISSUES: &str = "No open issues.";
pub const LOADING: &str = "Loading…";
pub const LOAD_MORE: &str = "Load more";
pub const SEARCH_ISSUES: &str = "Search issues";
pub const SORT_ISSUES: &str = "Sort issues";
pub const SORT: &str = "Sort";
pub const ANYONE: &str = "Anyone";
pub const TRACKER: &str = "Tracker";
pub const REFRESH_ISSUES: &str = "Refresh issues";
pub const FILTER: &str = "Filter";
pub const STATE: &str = "State";
pub const INVOLVEMENT: &str = "Involvement";
pub const PROJECTS: &str = "Projects";
pub const SHOW_ALL: &str = "Show all";
pub const LABELS: &str = "Labels";
pub const ANY: &str = "Any";
pub const ME: &str = "me";
pub const ASSIGNED_TO_FILTER: &str = "Assigned to";
pub const ASSIGNED_TO: &str = "Assigned to: {who}";
pub const LABEL_FILTER: &str = "Label: {label}";
pub const OPEN_AND_CLOSED: &str = "Open and closed";
pub const SHOWING_LOADED: &str = "{error} Showing the issues that loaded.";
pub const NOT_CONNECTED: &str = "Not connected to a server";
pub const NO_PERMISSION: &str = "You don't have permission to read issues.";
pub const ERROR: &str = "An error occurred.";

pub fn projects(count: u64) -> String {
    format!(
        "{count} {}",
        if count == 1 { "project" } else { "projects" }
    )
}

pub fn projects_hidden(count: usize) -> String {
    format!("{} hidden", projects(count as u64))
}
