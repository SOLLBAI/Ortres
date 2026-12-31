//! Verbatim copy from `apps/web/src/components/issue/IssuesPage.tsx`,
//! `IssueListFilterPickers.tsx`, `AssignedToSelect.tsx` (the issue names `AssignedToFilter.tsx`,
//! which is absent on main), and `IssueDetailPanel.tsx` for starting a thread. Tests compare
//! every string with those sources.

pub const OPEN: &str = "Open";
pub const CLOSED: &str = "Closed";
pub const ALL: &str = "All";
pub const EVERYONE: &str = "Everyone";
pub const OPENED_BY_ME: &str = "Opened by me";
pub const MENTIONING_ME: &str = "Mentioning me";
pub const RECENTLY_UPDATED: &str = "Recently updated";
pub const NEWEST: &str = "Newest";
pub const UNAVAILABLE: &str = "Unavailable";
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
pub const ISSUES_BREADCRUMB: &str = "Issues breadcrumb";
pub const ALL_WORK_BREADCRUMB: &str = "Pull requests and issues breadcrumb";
pub const ALL_WORK_TITLE: &str = "Pull requests and issues";
pub const SELECT_ISSUE_FIRST: &str = "Select an issue first";
pub const SEARCH_ISSUES: &str = "Search issues";
pub const SEARCH_ALL_WORK: &str = "Search pull requests and issues";
pub const SORT_ISSUES: &str = "Sort issues";
pub const SORT: &str = "Sort";
pub const FILTER_BY_TRACKER: &str = "Filter by tracker";
pub const REFRESH_ISSUES: &str = "Refresh issues";
pub const REFRESH_ALL_WORK: &str = "Refresh pull requests and issues";
pub const FILTERS: &str = "Filters";
pub const STATE: &str = "State";
pub const INVOLVEMENT: &str = "Involvement";
pub const PROJECTS: &str = "Projects";
pub const ALL_PROJECTS: &str = "All projects";
pub const LABELS: &str = "Labels";
pub const ANY: &str = "Any";
pub const SEARCH_PROJECTS: &str = "Search projects";
pub const SHOW_ALL: &str = "Show all";
pub const NO_MATCHING_PROJECTS: &str = "No matching projects.";
pub const SEARCH_LABELS: &str = "Search labels";
pub const NO_LABELS_FOUND: &str = "No labels found";
pub const LABELS_COULD_NOT_BE_READ: &str = "The labels could not be read";
pub const MORE_LABELS: &str = "More labels exist than are listed here.";
pub const ME: &str = "me";
pub const SEARCH_PEOPLE: &str = "Search people";
pub const PEOPLE_COULD_NOT_BE_READ: &str = "The people could not be read";
pub const MORE_PEOPLE: &str = "More people exist than are listed here.";
pub const START_THREAD: &str = "Start a thread on this issue";

pub fn hidden_count(hidden: usize) -> String {
    format!("{hidden} hidden")
}
pub fn label_count(count: usize) -> String {
    format!("{count} {}", if count == 1 { "label" } else { "labels" })
}
pub fn project_count(count: usize) -> String {
    format!(
        "{count} {}",
        if count == 1 { "project" } else { "projects" }
    )
}
pub fn new_updates(count: usize) -> String {
    format!("# new {}", if count == 1 { "update" } else { "updates" })
}
pub fn assigned_to(who: &str) -> String {
    format!("Assigned to: {who}")
}
pub fn provider_host(provider: &str, host: &str) -> String {
    format!("{provider} · {host}")
}
pub fn row_error(project: &str, message: &str) -> String {
    format!("{project}: {message}")
}
pub fn showing_loaded(error: &str) -> String {
    format!("{error} Showing the issues that loaded.")
}
