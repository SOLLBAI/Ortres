//! Issues list and filters (`#4207`, P9). Mirrors `IssuesPage.tsx`,
//! `IssueListFilterPickers.tsx`, `AssignedToSelect.tsx` (the issue's `AssignedToFilter.tsx` is
//! absent on main), `IssueRow.tsx`, `issuesSearch.logic.ts`, the list rules used from
//! `pullRequestList.logic.ts`, and `issueListPreferences.ts`.
//!
//! Server work is behind `IssueListMutations`; rendering is a pure projection of `ScreenState`.
//! Long groups are flattened and only the visible window is built; nothing uses a timer, so the
//! screen does not repaint while idle. `issueEntryKey` and `issueTrackerKey` reproduce the
//! existing helpers in `rust/crates/ortres-client/src/issue_list.rs`.

pub mod strings;

#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use strings as s;

// Temporary private stand-ins until F2 (`crate::theme`) and F3 (`crate::ui`) merge. Replace
// these modules with those crate-level items; no other change is needed.
pub(crate) mod theme {
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct Theme {
        pub foreground: u32,
        pub muted_foreground: u32,
        pub background: u32,
        pub destructive: u32,
        pub border: u32,
        pub row_height: f32,
    }
    impl Theme {
        pub fn dark() -> Self {
            Self {
                foreground: 0xf2f2f2,
                muted_foreground: 0x9ca3af,
                background: 0x111111,
                destructive: 0xef4444,
                border: 0x333333,
                row_height: 56.0,
            }
        }
        pub fn light() -> Self {
            Self {
                foreground: 0x18181b,
                muted_foreground: 0x71717a,
                background: 0xffffff,
                destructive: 0xdc2626,
                border: 0xe4e4e7,
                row_height: 56.0,
            }
        }
    }
}
pub(crate) mod ui {
    //! Temporary private controls/loading primitives until `crate::ui` (F3) merges.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Button {
        pub label: String,
        pub aria_label: Option<String>,
        pub disabled: bool,
        pub busy: bool,
    }
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Avatar {
        pub login: String,
        pub name: Option<String>,
    }
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct SelectOption {
        pub value: String,
        pub label: String,
        pub unavailable: Option<String>,
    }
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct SearchInput {
        pub label: String,
        pub placeholder: String,
        pub value: String,
    }
    #[derive(Clone, Debug, PartialEq)]
    pub struct Layout {
        pub width: f32,
        pub content_width: f32,
        pub row_height: f32,
        pub compact: bool,
    }
    pub fn layout_at(width: f32, row_height: f32) -> Layout {
        Layout {
            width,
            content_width: width.min(900.0),
            row_height,
            compact: width < 900.0,
        }
    }
    pub fn visible_range(
        scroll_rows: usize,
        len: usize,
        viewport_height: f32,
        row_height: f32,
    ) -> std::ops::Range<usize> {
        if len == 0 || row_height <= 0.0 || viewport_height <= 0.0 {
            return 0..0;
        }
        let first = scroll_rows.min(len);
        let visible = (viewport_height / row_height).ceil() as usize + 1;
        first..(first + visible).min(len)
    }
}
use theme::Theme;
use ui::{Avatar, Button, Layout, SearchInput, SelectOption};

pub const MAX_EXCLUDED_PROJECTS: usize = 1_000;
pub const MAX_LABELS: usize = 20;
pub const MAX_TEXT_CHARS: usize = 200;
pub const VISIBLE_CHOICES: usize = 30;
pub const PAGE_SIZE: usize = 10;
pub const ALL_PAGE_SIZE: usize = 20;
pub const ALL_MAX_ROWS: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Actor {
    pub login: String,
    pub name: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Label {
    pub name: String,
    pub color: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub id: String,
    pub environment_id: String,
    pub title: String,
    pub is_scratch: bool,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnvironmentInfo {
    pub id: String,
    pub label: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueState {
    Open,
    Closed,
}
impl IssueState {
    pub fn value(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IssueListState {
    Open,
    Closed,
    All,
}
impl IssueListState {
    pub fn value(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::All => "all",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Involvement {
    All,
    Assigned,
    Authored,
    Mentioned,
}
impl Involvement {
    pub fn value(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Assigned => "assigned",
            Self::Authored => "authored",
            Self::Mentioned => "mentioned",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sort {
    Updated,
    Created,
}
impl Sort {
    pub fn value(self) -> &'static str {
        match self {
            Self::Updated => "updated",
            Self::Created => "created",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueEntry {
    pub environment_id: String,
    pub project_id: String,
    pub project_title: String,
    pub tracker: String,
    pub provider_name: String,
    pub host: String,
    pub scope: String,
    pub key: String,
    pub display_key: String,
    pub title: String,
    pub state: IssueState,
    pub url: String,
    pub author: Option<Actor>,
    pub assignees: Vec<Actor>,
    pub mentions: Vec<String>,
    pub labels: Vec<Label>,
    pub comment_count: usize,
    pub updated_at: String,
    pub created_at: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackerSummary {
    pub tracker: String,
    pub provider_name: String,
    pub host: String,
    pub configured: bool,
    pub detail: Option<String>,
    pub project_count: usize,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueListError {
    pub environment_id: String,
    pub project_title: String,
    pub message: String,
    pub tracker: String,
    pub host: String,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CandidateScope {
    pub environment_id: String,
    pub tracker: String,
    pub host: String,
    pub scope: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Search {
    pub kinds_all: bool,
    pub who: Involvement,
    pub status: IssueListState,
    pub environment_id: Option<String>,
    pub project_id: Option<String>,
    pub hide_projects: Vec<(String, String)>,
    pub host: Option<String>,
    pub q: Option<String>,
    pub labels: Vec<String>,
    pub assignee: Option<String>,
    pub order: Option<Sort>,
    pub selected_environment_id: Option<String>,
    pub selected_project_id: Option<String>,
    pub selected_host: Option<String>,
    pub tracker: Option<String>,
    pub scope: Option<String>,
    pub key: Option<String>,
}
impl Default for Search {
    fn default() -> Self {
        Self {
            kinds_all: false,
            who: Involvement::All,
            status: IssueListState::Open,
            environment_id: None,
            project_id: None,
            hide_projects: Vec::new(),
            host: None,
            q: None,
            labels: Vec::new(),
            assignee: None,
            order: None,
            selected_environment_id: None,
            selected_project_id: None,
            selected_host: None,
            tracker: None,
            scope: None,
            key: None,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct RawSearch {
    pub kinds: Option<String>,
    pub who: Option<String>,
    pub status: Option<String>,
    pub environment_id: Option<String>,
    pub project_id: Option<String>,
    pub hide_projects: Vec<(Option<String>, Option<String>)>,
    pub host: Option<String>,
    pub q: Option<String>,
    pub label: Vec<String>,
    pub assignee: Option<String>,
    pub order: Option<String>,
    pub selected_environment_id: Option<String>,
    pub selected_project_id: Option<String>,
    pub selected_host: Option<String>,
    pub tracker: Option<String>,
    pub scope: Option<String>,
    pub key: Option<String>,
}

/// `bounded` in `issuesSearch.logic.ts`.
pub fn bounded_text(value: Option<&str>) -> Option<String> {
    let trimmed = value?.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(MAX_TEXT_CHARS).collect())
}
pub fn labels_from(raw: &[String]) -> Option<Vec<String>> {
    let names: Vec<String> = raw
        .iter()
        .filter_map(|name| bounded_text(Some(name)))
        .take(MAX_LABELS)
        .collect();
    (!names.is_empty()).then_some(names)
}
pub fn project_pairs(raw: &[(Option<String>, Option<String>)]) -> Option<Vec<(String, String)>> {
    let pairs: Vec<(String, String)> = raw
        .iter()
        .filter_map(|(env, project)| {
            Some((
                bounded_text(env.as_deref())?,
                bounded_text(project.as_deref())?,
            ))
        })
        .take(MAX_EXCLUDED_PROJECTS)
        .collect();
    (!pairs.is_empty()).then_some(pairs)
}
/// `issuesSearchFromUrl`.
pub fn issues_search_from_url(raw: &RawSearch) -> Search {
    let kinds_all = raw.kinds.as_deref() == Some("all");
    let who = if kinds_all {
        if raw.who.as_deref() == Some("authored") {
            Involvement::Authored
        } else {
            Involvement::All
        }
    } else {
        match raw.who.as_deref() {
            Some("assigned") => Involvement::Assigned,
            Some("authored") => Involvement::Authored,
            Some("mentioned") => Involvement::Mentioned,
            _ => Involvement::All,
        }
    };
    let status = match raw.status.as_deref() {
        Some("closed") => IssueListState::Closed,
        Some("all") => IssueListState::All,
        _ => IssueListState::Open,
    };
    Search {
        kinds_all,
        who,
        status,
        environment_id: bounded_text(raw.environment_id.as_deref()),
        project_id: bounded_text(raw.project_id.as_deref()),
        hide_projects: project_pairs(&raw.hide_projects).unwrap_or_default(),
        host: bounded_text(raw.host.as_deref()),
        q: bounded_text(raw.q.as_deref()),
        labels: labels_from(&raw.label).unwrap_or_default(),
        assignee: bounded_text(raw.assignee.as_deref()),
        order: (raw.order.as_deref() == Some("created")).then_some(Sort::Created),
        selected_environment_id: bounded_text(raw.selected_environment_id.as_deref()),
        selected_project_id: bounded_text(raw.selected_project_id.as_deref()),
        selected_host: bounded_text(raw.selected_host.as_deref()),
        tracker: bounded_text(raw.tracker.as_deref()),
        scope: bounded_text(raw.scope.as_deref()),
        key: bounded_text(raw.key.as_deref()),
    }
}
impl Search {
    /// What `issueListPreferences` remembers; assignee and "assigned to me" are never remembered.
    pub fn remembered(
        &self,
    ) -> (
        Involvement,
        IssueListState,
        Vec<(String, String)>,
        Option<String>,
        Option<String>,
        Vec<String>,
        Option<Sort>,
    ) {
        let who = if self.who == Involvement::Assigned {
            Involvement::All
        } else {
            self.who
        };
        (
            who,
            self.status,
            self.hide_projects.clone(),
            self.host.clone(),
            self.q.clone(),
            self.labels.clone(),
            self.order,
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueListInput {
    pub state: IssueListState,
    pub who: Involvement,
    pub labels: Vec<String>,
    pub assignee: Option<String>,
    pub host: Option<String>,
    pub q: Option<String>,
    pub sort: Sort,
    pub exclude_project_ids: Vec<String>,
    pub project_id: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueListScope {
    pub environment_id: Option<String>,
    pub project_id: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueListTarget {
    pub environment_id: String,
    pub input: IssueListInput,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectChoice {
    pub environment_id: String,
    pub id: String,
    pub title: String,
    pub environment_label: Option<String>,
}

/// `pullRequestProjectKey` / `issueProjectKeys` pair key.
pub fn project_key(environment_id: &str, project_id: &str) -> String {
    format!("[\"{environment_id}\",\"{project_id}\"]")
}
pub fn issue_project_keys(pairs: &[(String, String)]) -> HashSet<String> {
    pairs
        .iter()
        .map(|(env, project)| project_key(env, project))
        .collect()
}
/// `issueFilterProjects`: one choice per project; scratch projects stay.
pub fn issue_filter_projects(
    projects: &[Project],
    environment_labels: &HashMap<String, String>,
) -> Vec<ProjectChoice> {
    let mut seen = HashSet::new();
    projects
        .iter()
        .filter(|project| seen.insert(project_key(&project.environment_id, &project.id)))
        .map(|project| ProjectChoice {
            environment_id: project.environment_id.clone(),
            id: project.id.clone(),
            title: project.title.clone(),
            environment_label: environment_labels.get(&project.environment_id).cloned(),
        })
        .collect()
}
/// `issueListTargets` from `issuesSearch.logic.ts`.
pub fn issue_list_targets(
    environment_ids: &[String],
    projects: &[Project],
    hidden: &[(String, String)],
    input: &IssueListInput,
    scope: &IssueListScope,
) -> Vec<IssueListTarget> {
    let scoped_project_id = scope
        .project_id
        .as_deref()
        .filter(|project_id| {
            projects.iter().any(|project| {
                project.id == *project_id
                    && (scope.environment_id.is_none()
                        || Some(&project.environment_id) == scope.environment_id.as_ref())
            })
        })
        .map(str::to_owned);
    let scoped_envs: Vec<String> = environment_ids
        .iter()
        .filter(|environment_id| {
            scoped_project_id.is_none()
                || scope.environment_id.is_none()
                || scope.environment_id.as_ref() == Some(*environment_id)
        })
        .cloned()
        .collect();
    let mut scoped_input = input.clone();
    if let Some(project_id) = &scoped_project_id {
        scoped_input.project_id = Some(project_id.clone());
    }
    let keys = issue_project_keys(hidden);
    let mut targets = Vec::new();
    for environment_id in scoped_envs {
        let own: Vec<&Project> = projects
            .iter()
            .filter(|project| project.environment_id == environment_id)
            .collect();
        if !own.is_empty()
            && own
                .iter()
                .all(|project| keys.contains(&project_key(&project.environment_id, &project.id)))
        {
            continue;
        }
        let mut exclude: Vec<String> = if !own.is_empty() {
            own.iter()
                .filter(|project| keys.contains(&project_key(&project.environment_id, &project.id)))
                .map(|project| project.id.clone())
                .collect()
        } else {
            hidden
                .iter()
                .filter(|(env, _)| env == &environment_id)
                .map(|(_, project_id)| project_id.clone())
                .collect()
        };
        exclude.truncate(MAX_EXCLUDED_PROJECTS);
        let mut target_input = scoped_input.clone();
        if !exclude.is_empty() {
            target_input.exclude_project_ids = exclude;
        }
        targets.push(IssueListTarget {
            environment_id,
            input: target_input,
        });
    }
    targets
}

/// `pullRequestEntryKey` shape adapted for issues; also mirrors existing Rust `issueEntryKey`.
pub fn issue_entry_key(entry: &IssueEntry) -> String {
    format!(
        "{}\u{0}{}\u{0}{}\u{0}{}",
        entry.project_id,
        entry.host.to_lowercase(),
        entry.scope.to_lowercase(),
        entry.key
    )
}
pub fn issue_tracker_key(tracker: &str, host: &str) -> String {
    format!("{tracker} {}", host.to_lowercase())
}
pub fn issue_order(sort: Sort, left: &IssueEntry, right: &IssueEntry) -> std::cmp::Ordering {
    let left_date = if sort == Sort::Created {
        &left.created_at
    } else {
        &left.updated_at
    };
    let right_date = if sort == Sort::Created {
        &right.created_at
    } else {
        &right.updated_at
    };
    right_date.cmp(left_date)
}
pub fn matches_list_query(entry: &IssueEntry, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    format!(
        "#{} {} {} {}",
        entry.display_key,
        entry.title,
        entry.project_title,
        entry
            .author
            .as_ref()
            .map(|a| a.login.as_str())
            .unwrap_or("")
    )
    .to_lowercase()
    .contains(&query)
}
fn login_is(actor: &Actor, viewer: &str) -> bool {
    actor.login.eq_ignore_ascii_case(viewer)
}
pub fn matches_issue_filters(
    entry: &IssueEntry,
    input: &IssueListInput,
    viewer: Option<&str>,
) -> bool {
    if let Some(project_id) = &input.project_id {
        if &entry.project_id != project_id {
            return false;
        }
    }
    if input.state != IssueListState::All && entry.state.value() != input.state.value() {
        return false;
    }
    if let Some(host) = &input.host {
        if entry.host.to_lowercase() != host.to_lowercase() {
            return false;
        }
    }
    match input.who {
        Involvement::All => {}
        Involvement::Authored => {
            if viewer.is_none_or(|viewer| {
                !entry
                    .author
                    .as_ref()
                    .is_some_and(|author| login_is(author, viewer))
            }) {
                return false;
            }
        }
        Involvement::Assigned => {
            if viewer.is_none_or(|viewer| !entry.assignees.iter().any(|a| login_is(a, viewer))) {
                return false;
            }
        }
        Involvement::Mentioned => {
            if viewer.is_none_or(|viewer| {
                !entry
                    .mentions
                    .iter()
                    .any(|login| login.eq_ignore_ascii_case(viewer))
            }) {
                return false;
            }
        }
    }
    if let Some(assignee) = &input.assignee {
        if !entry.assignees.iter().any(|a| login_is(a, assignee)) {
            return false;
        }
    }
    let labels: HashSet<String> = entry
        .labels
        .iter()
        .map(|label| label.name.trim().to_lowercase())
        .collect();
    if !input
        .labels
        .iter()
        .all(|wanted| labels.contains(&wanted.trim().to_lowercase()))
    {
        return false;
    }
    input
        .q
        .as_deref()
        .is_none_or(|query| matches_list_query(entry, query))
}
/// `narrowPullRequestsToFilters` state/project/host slice, plus the issue filters.
pub fn filter_issues(
    entries: &[IssueEntry],
    input: &IssueListInput,
    viewer: Option<&str>,
) -> Vec<IssueEntry> {
    let mut rows: Vec<IssueEntry> = entries
        .iter()
        .filter(|entry| matches_issue_filters(entry, input, viewer))
        .cloned()
        .collect();
    rows.sort_by(|a, b| {
        issue_order(input.sort, a, b).then_with(|| issue_entry_key(a).cmp(&issue_entry_key(b)))
    });
    rows
}

pub fn resolve_project_scope(
    project_id: Option<&str>,
    projects: &[Project],
    projects_known: bool,
) -> Option<String> {
    let project_id = project_id?;
    if !projects_known {
        return Some(project_id.to_owned());
    }
    projects
        .iter()
        .any(|project| project.id == project_id)
        .then(|| project_id.to_owned())
}
pub fn find_scoped_project<'a>(
    projects: &'a [Project],
    environment_id: Option<&str>,
    project_id: Option<&str>,
) -> Option<&'a Project> {
    let project_id = project_id?;
    let matches: Vec<&Project> = projects
        .iter()
        .filter(|project| project.id == project_id)
        .collect();
    if let Some(environment_id) = environment_id {
        matches
            .into_iter()
            .find(|project| project.environment_id == environment_id)
    } else if matches.len() == 1 {
        matches.first().copied()
    } else {
        None
    }
}
pub fn resolve_query_environment_ids(
    environment_ids: &[String],
    projects: &[Project],
    scoped_project: Option<&Project>,
    scoped_project_id: Option<&str>,
    projects_known: bool,
) -> Vec<String> {
    if let Some(project) = scoped_project {
        return environment_ids
            .iter()
            .filter(|id| *id == &project.environment_id)
            .cloned()
            .collect();
    }
    match scoped_project_id {
        None => environment_ids.to_vec(),
        Some(_) if !projects_known => environment_ids.to_vec(),
        Some(project_id) => {
            let holders: HashSet<&str> = projects
                .iter()
                .filter(|p| p.id == project_id)
                .map(|p| p.environment_id.as_str())
                .collect();
            environment_ids
                .iter()
                .filter(|id| holders.contains(id.as_str()))
                .cloned()
                .collect()
        }
    }
}
pub fn resolve_selected_environment_id<'a>(
    named: Option<&'a str>,
    known: &HashSet<&str>,
    fallback: Option<&'a str>,
) -> Option<&'a str> {
    match named {
        None => fallback,
        Some(id) if known.contains(id) => Some(id),
        Some(_) => fallback,
    }
}
/// `matchesChoice` from `IssueListFilterPickers.tsx`.
pub fn matches_choice(needle: &str, fields: &[Option<&str>]) -> bool {
    needle.is_empty()
        || fields
            .iter()
            .flatten()
            .any(|field| field.to_lowercase().contains(needle))
}
pub fn visible_choices(selected: &[String], found: &[Label], query: &str) -> Vec<Label> {
    let needle = query.trim().to_lowercase();
    let matching: Vec<Label> = found
        .iter()
        .filter(|label| matches_choice(&needle, &[Some(label.name.as_str())]))
        .cloned()
        .collect();
    let mut visible: Vec<Label> = selected
        .iter()
        .filter(|name| !matching.iter().any(|label| &label.name == *name))
        .map(|name| Label {
            name: name.clone(),
            color: None,
        })
        .collect();
    visible.extend(matching);
    visible.truncate(VISIBLE_CHOICES);
    visible
}
pub fn visible_people(
    value: Option<&str>,
    listed: &[Actor],
    known: &[Actor],
    query: &str,
) -> Vec<Actor> {
    let mut people: HashMap<String, Actor> = HashMap::new();
    {
        let mut add = |actor: Actor| {
            people.entry(actor.login.to_lowercase()).or_insert(actor);
        };
        if let Some(login) = value {
            add(Actor {
                login: login.to_owned(),
                name: None,
            });
        }
        listed.iter().cloned().for_each(&mut add);
        known.iter().cloned().for_each(&mut add);
    }
    let needle = query.trim().to_lowercase();
    let mut rows: Vec<Actor> = people
        .into_values()
        .filter(|actor| {
            matches_choice(
                &needle,
                &[Some(actor.login.as_str()), actor.name.as_deref()],
            )
        })
        .collect();
    rows.sort_by(|a, b| a.login.to_lowercase().cmp(&b.login.to_lowercase()));
    rows.truncate(VISIBLE_CHOICES);
    rows
}

// ---- Screen state, toolbar, groups and mutations ----

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Connection {
    Connected { can_read: bool },
    Denied,
    Disconnected(String),
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidates {
    pub pending: bool,
    pub error: Option<String>,
    pub truncated: bool,
    pub labels: Vec<Label>,
    pub assignees: Vec<Actor>,
}
impl Default for Candidates {
    fn default() -> Self {
        Self {
            pending: false,
            error: None,
            truncated: false,
            labels: Vec::new(),
            assignees: Vec::new(),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadyData {
    pub entries: Vec<IssueEntry>,
    pub trackers: Vec<TrackerSummary>,
    pub errors: Vec<IssueListError>,
    pub more: Vec<(String, String)>,
    pub error: Option<String>,
    pub next_page_failed: Option<String>,
    pub loading_more: Option<(String, String)>,
    pub refreshing: bool,
    pub answers_pending: bool,
    pub from_snapshot: bool,
    pub new_updates: usize,
    pub candidates: Candidates,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadState {
    Loading,
    Ready(ReadyData),
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct ScreenState {
    pub search: Search,
    pub environments: Vec<EnvironmentInfo>,
    pub projects: Vec<Project>,
    pub viewer: Option<String>,
    pub connection: Connection,
    pub issues_supported: bool,
    pub load: LoadState,
    pub filter_menu_open: bool,
    pub assigned_open: bool,
    pub label_query: String,
    pub project_query: String,
    pub people_query: String,
    pub selected_key: Option<String>,
    pub focus_row: usize,
    pub focus_toolbar: usize,
    pub candidate_scopes: Vec<CandidateScope>,
}
impl ScreenState {
    pub fn loading() -> Self {
        Self {
            search: Search::default(),
            environments: Vec::new(),
            projects: Vec::new(),
            viewer: None,
            connection: Connection::Connected { can_read: true },
            issues_supported: true,
            load: LoadState::Loading,
            filter_menu_open: false,
            assigned_open: false,
            label_query: String::new(),
            project_query: String::new(),
            people_query: String::new(),
            selected_key: None,
            focus_row: 0,
            focus_toolbar: 0,
            candidate_scopes: Vec::new(),
        }
    }
    pub fn ready(
        search: Search,
        environments: Vec<EnvironmentInfo>,
        projects: Vec<Project>,
        viewer: Option<&str>,
        data: ReadyData,
    ) -> Self {
        let mut state = Self::loading();
        state.search = search;
        state.environments = environments;
        state.projects = projects;
        state.viewer = viewer.map(str::to_owned);
        state.load = LoadState::Ready(data);
        state
    }
    pub fn data(&self) -> Option<&ReadyData> {
        if let LoadState::Ready(data) = &self.load {
            Some(data)
        } else {
            None
        }
    }
    pub fn data_mut(&mut self) -> Option<&mut ReadyData> {
        if let LoadState::Ready(data) = &mut self.load {
            Some(data)
        } else {
            None
        }
    }
    pub fn can_read(&self) -> bool {
        self.issues_supported && matches!(self.connection, Connection::Connected { can_read: true })
    }
    pub fn loading_visible(&self) -> bool {
        matches!(self.load, LoadState::Loading)
    }
    pub fn unsupported_visible(&self) -> bool {
        !self.issues_supported
    }
    pub fn denied_visible(&self) -> bool {
        matches!(self.connection, Connection::Denied)
    }
    pub fn disconnected_message(&self) -> Option<&str> {
        if let Connection::Disconnected(message) = &self.connection {
            Some(message)
        } else {
            None
        }
    }
    pub fn failed_message(&self) -> Option<&str> {
        if let LoadState::Failed(message) = &self.load {
            Some(message)
        } else {
            None
        }
    }
    pub fn every_project_hidden(&self) -> bool {
        let scope_env = self.search.environment_id.as_deref();
        let projects: Vec<&Project> = self
            .projects
            .iter()
            .filter(|project| scope_env.is_none_or(|env| project.environment_id == env))
            .collect();
        !projects.is_empty()
            && !self.search.hide_projects.is_empty()
            && projects.iter().all(|project| {
                self.search
                    .hide_projects
                    .iter()
                    .any(|(env, id)| env == &project.environment_id && id == &project.id)
            })
    }
    pub fn toolbar_controls(&self) -> Vec<ToolbarControl> {
        let enabled = self.can_read();
        let mut controls = vec![
            ToolbarControl::Search,
            ToolbarControl::Assigned,
            ToolbarControl::Sort,
            ToolbarControl::Filters,
        ];
        if self.host_options().len() > 1 {
            controls.push(ToolbarControl::Tracker);
        }
        controls.push(ToolbarControl::Refresh);
        if !enabled {
            controls.clear();
            controls.push(ToolbarControl::Refresh);
        }
        controls
    }
    pub fn host_options(&self) -> Vec<SelectOption> {
        let mut options = vec![SelectOption {
            value: String::new(),
            label: s::ALL.to_owned(),
            unavailable: None,
        }];
        let Some(data) = self.data() else {
            return options;
        };
        let mut hosts: HashMap<String, &TrackerSummary> = HashMap::new();
        for tracker in &data.trackers {
            match hosts.get(&tracker.host) {
                Some(existing) if existing.configured || !tracker.configured => {}
                _ => {
                    hosts.insert(tracker.host.clone(), tracker);
                }
            }
        }
        if let Some(chosen) = &self.search.host {
            if !hosts.contains_key(chosen) {
                options.push(SelectOption {
                    value: chosen.clone(),
                    label: chosen.clone(),
                    unavailable: None,
                });
            }
        }
        let mut list: Vec<&TrackerSummary> = hosts.values().copied().collect();
        list.sort_by(|a, b| {
            issue_tracker_key(&a.tracker, &a.host).cmp(&issue_tracker_key(&b.tracker, &b.host))
        });
        for tracker in list {
            let label = if hosts.len() > 1 && tracker.provider_name == tracker.host {
                tracker.host.clone()
            } else {
                format!("{} ({})", tracker.provider_name, tracker.host)
            };
            options.push(SelectOption {
                value: tracker.host.clone(),
                label,
                unavailable: (!tracker.configured).then(|| {
                    tracker
                        .detail
                        .clone()
                        .unwrap_or_else(|| s::UNAVAILABLE.to_owned())
                }),
            });
        }
        options
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolbarControl {
    Search,
    Assigned,
    Sort,
    Filters,
    Tracker,
    Refresh,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Mutation {
    Refresh,
    Retry,
    LoadMore {
        environment_id: String,
        host: String,
    },
    RetryNextPage,
    LoadFilterCandidates {
        scopes: Vec<CandidateScope>,
    },
    RefreshAll,
    SelectIssue {
        key: String,
    },
    StartThread {
        entry_key: String,
    },
    SavePreferences {
        who: Involvement,
        status: IssueListState,
        hide_projects: Vec<(String, String)>,
        host: Option<String>,
        q: Option<String>,
        labels: Vec<String>,
        order: Option<Sort>,
    },
    UpdateSearch {
        search: Search,
    },
}
pub trait IssueListMutations {
    fn reload(&mut self, request: ReloadRequest);
    fn load_more(&mut self, environment_id: &str, host: &str);
    fn retry_next_page(&mut self);
    fn load_filter_candidates(&mut self, scopes: &[CandidateScope]);
    fn refresh(&mut self, all_work: bool);
    fn select_issue(&mut self, key: &str);
    fn start_thread(&mut self, entry_key: &str);
    fn save_preferences(&mut self, search: &Search);
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReloadRequest {
    pub targets: Vec<IssueListTarget>,
    pub search: Search,
}
/// The one place server calls leave the screen.
pub fn dispatch(
    state: &ScreenState,
    mutation: Mutation,
    callbacks: &mut dyn IssueListMutations,
) -> bool {
    match &mutation {
        Mutation::Refresh => {
            if !state.can_read() {
                return false;
            }
            callbacks.refresh(false);
        }
        Mutation::RefreshAll => {
            if !state.can_read() {
                return false;
            }
            callbacks.refresh(true);
        }
        Mutation::Retry => {
            if !state.can_read() {
                return false;
            }
            let request = reload_request(state);
            callbacks.reload(request);
        }
        Mutation::LoadMore {
            environment_id,
            host,
        } => {
            if !state.can_read() {
                return false;
            }
            callbacks.load_more(environment_id, host);
        }
        Mutation::RetryNextPage => {
            if !state.can_read() {
                return false;
            }
            callbacks.retry_next_page();
        }
        Mutation::LoadFilterCandidates { scopes } => {
            if !state.can_read() {
                return false;
            }
            callbacks.load_filter_candidates(scopes);
        }
        Mutation::SelectIssue { key } => callbacks.select_issue(key),
        Mutation::StartThread { entry_key } => {
            if !state.can_read() {
                return false;
            }
            callbacks.start_thread(entry_key);
        }
        Mutation::SavePreferences { .. } => {
            callbacks.save_preferences(&state.search);
        }
        Mutation::UpdateSearch { .. } => {
            callbacks.save_preferences(&state.search);
        }
    }
    true
}
pub fn reload_request(state: &ScreenState) -> ReloadRequest {
    let environment_ids: Vec<String> = state
        .environments
        .iter()
        .map(|env| env.id.clone())
        .collect();
    let scope = IssueListScope {
        environment_id: state.search.environment_id.clone(),
        project_id: state.search.project_id.clone(),
    };
    let input = IssueListInput {
        state: state.search.status,
        who: state.search.who,
        labels: state.search.labels.clone(),
        assignee: state.search.assignee.clone(),
        host: state.search.host.clone(),
        q: state.search.q.clone(),
        sort: state.search.order.unwrap_or(Sort::Updated),
        exclude_project_ids: Vec::new(),
        project_id: None,
    };
    let env_ids = match &state.search.environment_id {
        Some(env) => vec![env.clone()],
        None => environment_ids,
    };
    let targets = issue_list_targets(
        &env_ids,
        &state.projects,
        &state.search.hide_projects,
        &input,
        &scope,
    );
    ReloadRequest {
        targets,
        search: state.search.clone(),
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FilterChange {
    State(IssueListState),
    Who(Involvement),
    Sort(Sort),
    Query(Option<String>),
    Host(Option<String>),
    Assignee(Option<String>),
    ToggleLabel(String),
    ToggleHiddenProject(String, String),
    ShowAllProjects,
    ClearFilters,
}
pub fn reduce_filter_change(state: &mut ScreenState, change: FilterChange) {
    match change {
        FilterChange::State(status) => state.search.status = status,
        FilterChange::Who(who) => state.search.who = who,
        FilterChange::Sort(sort) => {
            state.search.order = if sort == Sort::Created {
                Some(Sort::Created)
            } else {
                None
            }
        }
        FilterChange::Query(q) => state.search.q = bounded_text(q.as_deref()),
        FilterChange::Host(host) => state.search.host = bounded_text(host.as_deref()),
        FilterChange::Assignee(assignee) => {
            state.search.assignee = bounded_text(assignee.as_deref());
            if state.search.assignee.is_none() && state.search.who == Involvement::Assigned {
                state.search.who = Involvement::All;
            }
        }
        FilterChange::ToggleLabel(name) => {
            if let Some(index) = state.search.labels.iter().position(|label| label == &name) {
                state.search.labels.remove(index);
            } else if state.search.labels.len() < MAX_LABELS {
                state.search.labels.push(name);
            }
        }
        FilterChange::ToggleHiddenProject(env, project) => {
            if let Some(index) = state
                .search
                .hide_projects
                .iter()
                .position(|pair| pair.0 == env && pair.1 == project)
            {
                state.search.hide_projects.remove(index);
            } else if state.search.hide_projects.len() < MAX_EXCLUDED_PROJECTS {
                state.search.hide_projects.push((env, project));
            }
        }
        FilterChange::ShowAllProjects => state.search.hide_projects.clear(),
        FilterChange::ClearFilters => {
            state.search.status = IssueListState::Open;
            state.search.who = Involvement::All;
            state.search.labels.clear();
            state.search.assignee = None;
            state.search.host = None;
            state.search.q = None;
            state.search.order = None;
            state.search.hide_projects.clear();
        }
    }
    state.focus_row = 0;
}
/// Updates the filter and writes remembered preferences through the same dispatch boundary.
pub fn apply_filter_change(
    state: &mut ScreenState,
    change: FilterChange,
    callbacks: &mut dyn IssueListMutations,
) {
    reduce_filter_change(state, change);
    let _ = dispatch(
        state,
        Mutation::UpdateSearch {
            search: state.search.clone(),
        },
        callbacks,
    );
    if state.can_read() {
        let _ = dispatch(state, Mutation::Refresh, callbacks);
    }
}
pub fn filter_count(search: &Search) -> usize {
    usize::from(search.status != IssueListState::Open)
        + usize::from(search.who != Involvement::All && search.who != Involvement::Assigned)
        + usize::from(!search.hide_projects.is_empty())
        + search.labels.len()
}
/// Whether the page shows a filter chip: the menu's count plus the filters with their own button.
pub fn has_active_filters(search: &Search) -> bool {
    filter_count(search) > 0
        || search.who == Involvement::Assigned
        || search.assignee.is_some()
        || search.host.is_some()
}

// ---- Grouped view ----

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowModel {
    pub key: String,
    pub focused: bool,
    pub selected: bool,
    pub state: IssueState,
    pub display_key: String,
    pub title: String,
    pub comment_count: usize,
    pub author: Option<Actor>,
    pub assignees: Vec<Actor>,
    pub tracker: Option<String>,
    pub scope: Option<String>,
    pub environment_label: Option<String>,
    pub labels: Vec<Label>,
    pub labels_more: usize,
    pub updated_at: String,
    pub start_thread_label: &'static str,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListItem {
    Header {
        key: String,
        provider: String,
        host: Option<String>,
        scope_label: String,
        detail: Option<String>,
    },
    Error {
        text: String,
    },
    EmptyGroup {
        text: &'static str,
    },
    Row(RowModel),
    LoadMore {
        environment_id: String,
        host: String,
        label: &'static str,
        disabled: bool,
    },
}
impl ListItem {
    pub fn height(&self, row_height: f32) -> f32 {
        match self {
            Self::Header { .. } => row_height * 0.6,
            Self::Error { .. } | Self::EmptyGroup { .. } => row_height * 0.5,
            Self::Row(_) | Self::LoadMore { .. } => row_height,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Range {
    pub start: usize,
    pub end: usize,
}
#[derive(Clone, Debug, PartialEq)]
pub struct VisibleItem {
    pub index: usize,
    pub top: f32,
    pub item: ListItem,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ToolbarView {
    pub breadcrumb: &'static str,
    pub title: &'static str,
    pub search: SearchInput,
    pub assigned: Button,
    pub sort: Button,
    pub filters: Button,
    pub filter_count: usize,
    pub tracker: Option<(Button, Vec<SelectOption>, String)>,
    pub refresh: Button,
    pub controls: Vec<ToolbarControl>,
    pub focused_control: usize,
    pub filter_sections: Vec<(&'static str, Vec<(String, bool)>)>,
    pub project_choices: Vec<(String, bool)>,
    pub label_choices: Vec<(String, bool, Option<String>)>,
    pub people_choices: Vec<Avatar>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct ScreenView {
    pub layout: Layout,
    pub toolbar: ToolbarView,
    pub items: Vec<VisibleItem>,
    pub total_items: usize,
    pub loading: bool,
    pub unsupported: bool,
    pub no_permission: bool,
    pub disconnected: Option<String>,
    pub every_project_hidden: bool,
    pub no_trackers: bool,
    pub failure: Option<String>,
    pub next_page_failure: Option<&'static str>,
    pub notice: Option<String>,
    pub updates_notice: Option<String>,
    pub retry: Option<Button>,
    pub select_issue_hint: Option<&'static str>,
    pub start_thread: Option<Button>,
    pub ghost_rows: usize,
}

pub fn build_items(state: &ScreenState) -> Vec<ListItem> {
    let Some(data) = state.data() else {
        return Vec::new();
    };
    if state.every_project_hidden() || data.trackers.is_empty() {
        return Vec::new();
    }
    let mut items = Vec::new();
    let viewer = state.viewer.as_deref();
    let environment_labels: HashMap<&str, &str> = state
        .environments
        .iter()
        .map(|env| (env.id.as_str(), env.label.as_str()))
        .collect();
    let multi_env = state.environments.len() > 1;
    let mut groups: Vec<&TrackerSummary> = data.trackers.iter().collect();
    groups.sort_by(|a, b| {
        issue_tracker_key(&a.tracker, &a.host).cmp(&issue_tracker_key(&b.tracker, &b.host))
    });
    let multi_tracker = groups.len() > 1;
    let all_filtered: Vec<IssueEntry> = filter_issues(
        &data.entries,
        &IssueListInput {
            state: state.search.status,
            who: state.search.who,
            labels: state.search.labels.clone(),
            assignee: state.search.assignee.clone(),
            host: None,
            q: state.search.q.clone(),
            sort: state.search.order.unwrap_or(Sort::Updated),
            exclude_project_ids: Vec::new(),
            project_id: state.search.project_id.clone(),
        },
        viewer,
    );
    for tracker in groups {
        if let Some(host_filter) = &state.search.host {
            if host_filter.to_lowercase() != tracker.host.to_lowercase() {
                continue;
            }
        }
        let key = issue_tracker_key(&tracker.tracker, &tracker.host);
        let rows: Vec<&IssueEntry> = all_filtered
            .iter()
            .filter(|entry| issue_tracker_key(&entry.tracker, &entry.host) == key)
            .collect();
        let show_scope = rows
            .iter()
            .map(|row| row.scope.to_lowercase())
            .collect::<HashSet<_>>()
            .len()
            > 1;
        let detail = (!tracker.configured).then(|| {
            tracker
                .detail
                .clone()
                .unwrap_or_else(|| s::TRACKER_CANNOT_BE_READ.to_owned())
        });
        let scope_label = s::project_count(tracker.project_count);
        items.push(ListItem::Header {
            key: key.clone(),
            provider: tracker.provider_name.clone(),
            host: (tracker.provider_name.to_lowercase() != tracker.host)
                .then(|| tracker.host.clone()),
            scope_label,
            detail,
        });
        for error in data
            .errors
            .iter()
            .filter(|error| issue_tracker_key(&error.tracker, &error.host) == key)
        {
            items.push(ListItem::Error {
                text: s::row_error(&error.project_title, &error.message),
            });
        }
        if tracker.configured
            && rows.is_empty()
            && !data
                .errors
                .iter()
                .any(|error| issue_tracker_key(&error.tracker, &error.host) == key)
        {
            items.push(ListItem::EmptyGroup {
                text: if state
                    .search
                    .q
                    .as_deref()
                    .is_some_and(|q| !q.trim().is_empty())
                {
                    s::NOTHING_MATCHES
                } else if has_active_filters(&state.search) {
                    s::NO_ISSUES_MATCH_FILTERS
                } else {
                    s::NO_OPEN_ISSUES
                },
            });
        }
        for (index, entry) in rows.iter().enumerate() {
            let entry_key = issue_entry_key(entry);
            let issue_index = all_filtered
                .iter()
                .position(|other| issue_entry_key(other) == entry_key)
                .unwrap_or(index);
            items.push(ListItem::Row(RowModel {
                key: entry_key.clone(),
                focused: state.focus_row == issue_index,
                selected: state.selected_key.as_deref() == Some(entry_key.as_str()),
                state: entry.state,
                display_key: entry.display_key.clone(),
                title: entry.title.clone(),
                comment_count: entry.comment_count,
                author: entry.author.clone(),
                assignees: entry.assignees.iter().take(2).cloned().collect(),
                tracker: multi_tracker.then(|| entry.provider_name.clone()),
                scope: show_scope.then(|| entry.scope.clone()),
                environment_label: multi_env.then(|| {
                    environment_labels
                        .get(entry.environment_id.as_str())
                        .copied()
                        .unwrap_or(entry.environment_id.as_str())
                        .to_owned()
                }),
                labels: entry.labels.iter().take(3).cloned().collect(),
                labels_more: entry.labels.len().saturating_sub(3),
                updated_at: entry.updated_at.clone(),
                start_thread_label: s::START_THREAD,
            }));
        }
        for (environment_id, host) in data.more.iter().filter(|(env, host)| {
            host.to_lowercase() == tracker.host.to_lowercase()
                && state.environments.iter().any(|e| &e.id == env)
        }) {
            let loading = data
                .loading_more
                .as_ref()
                .is_some_and(|(loading_env, loading_host)| {
                    loading_env == environment_id
                        && loading_host.to_lowercase() == host.to_lowercase()
                });
            let label = if loading {
                s::LOADING
            } else if data.next_page_failed.is_some() {
                s::RETRY
            } else {
                s::LOAD_MORE
            };
            items.push(ListItem::LoadMore {
                environment_id: environment_id.clone(),
                host: host.clone(),
                label,
                disabled: data.loading_more.is_some(),
            });
        }
    }
    items
}

fn toolbar(state: &ScreenState) -> ToolbarView {
    let enabled = state.can_read();
    let everything = state.search.kinds_all;
    let search_label = if everything {
        s::SEARCH_ALL_WORK
    } else {
        s::SEARCH_ISSUES
    };
    let assigned_who = state.search.assignee.clone().unwrap_or_else(|| {
        if state.search.who == Involvement::Assigned {
            s::ME.to_owned()
        } else {
            s::ALL.to_owned()
        }
    });
    // "All" and the only tracker leave nothing to choose.
    let has_host_filter = state.host_options().len() > 2;
    let data = state.data();
    let candidate_labels = data.map(|d| d.candidates.labels.as_slice()).unwrap_or(&[]);
    let label_choices = visible_choices(&state.search.labels, candidate_labels, &state.label_query)
        .into_iter()
        .map(|label| {
            let selected = state.search.labels.contains(&label.name);
            (label.name, selected, label.color)
        })
        .collect();
    let project_choices = issue_filter_projects(
        &state.projects,
        &state
            .environments
            .iter()
            .map(|e| (e.id.clone(), e.label.clone()))
            .collect(),
    )
    .into_iter()
    .filter(|project| {
        matches_choice(
            &state.project_query.trim().to_lowercase(),
            &[Some(project.title.as_str())],
        )
    })
    .map(|project| {
        let selected = !state
            .search
            .hide_projects
            .iter()
            .any(|(env, id)| env == &project.environment_id && id == &project.id);
        (project.title, selected)
    })
    .collect();
    let listed: Vec<Actor> = data
        .map(|d| {
            d.entries
                .iter()
                .flat_map(|entry| entry.assignees.iter().cloned())
                .collect()
        })
        .unwrap_or_default();
    let known = data
        .map(|d| d.candidates.assignees.as_slice())
        .unwrap_or(&[]);
    let people_choices = visible_people(
        state.search.assignee.as_deref(),
        &listed,
        known,
        &state.people_query,
    )
    .into_iter()
    .map(|actor| Avatar {
        login: actor.login,
        name: actor.name,
    })
    .collect();
    let filters = vec![
        (
            s::STATE,
            vec![
                (
                    s::OPEN.to_owned(),
                    state.search.status == IssueListState::Open,
                ),
                (
                    s::CLOSED.to_owned(),
                    state.search.status == IssueListState::Closed,
                ),
                (
                    s::ALL.to_owned(),
                    state.search.status == IssueListState::All,
                ),
            ],
        ),
        (
            s::INVOLVEMENT,
            vec![
                (
                    s::EVERYONE.to_owned(),
                    state.search.who == Involvement::All
                        || state.search.who == Involvement::Assigned,
                ),
                (
                    s::OPENED_BY_ME.to_owned(),
                    state.search.who == Involvement::Authored,
                ),
                (
                    s::MENTIONING_ME.to_owned(),
                    state.search.who == Involvement::Mentioned,
                ),
            ],
        ),
    ];
    ToolbarView {
        breadcrumb: if everything {
            s::ALL_WORK_BREADCRUMB
        } else {
            s::ISSUES_BREADCRUMB
        },
        title: if everything {
            s::ALL_WORK_TITLE
        } else {
            s::ALL_WORK_TITLE
        },
        search: SearchInput {
            label: search_label.to_owned(),
            placeholder: search_label.to_owned(),
            value: state.search.q.clone().unwrap_or_default(),
        },
        assigned: Button {
            label: s::assigned_to(&assigned_who),
            aria_label: Some(s::assigned_to(&assigned_who)),
            disabled: !enabled,
            busy: false,
        },
        sort: Button {
            label: s::SORT.to_owned(),
            aria_label: Some(s::SORT_ISSUES.to_owned()),
            disabled: !enabled,
            busy: false,
        },
        filters: Button {
            label: s::FILTERS.to_owned(),
            aria_label: Some(s::FILTERS.to_owned()),
            disabled: !enabled,
            busy: false,
        },
        filter_count: filter_count(&state.search),
        tracker: has_host_filter.then(|| {
            (
                Button {
                    label: s::FILTER_BY_TRACKER.to_owned(),
                    aria_label: Some(s::FILTER_BY_TRACKER.to_owned()),
                    disabled: !enabled,
                    busy: false,
                },
                state.host_options(),
                state.search.host.clone().unwrap_or_default(),
            )
        }),
        refresh: Button {
            label: s::REFRESH_ALL_WORK.to_owned(),
            aria_label: Some(
                if everything {
                    s::REFRESH_ALL_WORK
                } else {
                    s::REFRESH_ISSUES
                }
                .to_owned(),
            ),
            disabled: !enabled || data.is_some_and(|d| d.refreshing),
            busy: data.is_some_and(|d| d.refreshing),
        },
        controls: state.toolbar_controls(),
        focused_control: state.focus_toolbar,
        filter_sections: filters,
        project_choices,
        label_choices,
        people_choices,
    }
}

pub fn view(
    state: &ScreenState,
    theme: &Theme,
    viewport_height: f32,
    scroll_rows: usize,
) -> ScreenView {
    let layout = ui::layout_at(900.0, theme.row_height);
    let all = if state.unsupported_visible()
        || state.denied_visible()
        || state.disconnected_message().is_some()
    {
        Vec::new()
    } else {
        build_items(state)
    };
    let total_items = all.len();
    let mut items = Vec::new();
    let mut tops: Vec<f32> = Vec::with_capacity(total_items);
    let mut y = 0.0;
    for item in &all {
        tops.push(y);
        y += item.height(theme.row_height);
    }
    if viewport_height <= 0.0 {
        for (index, item) in all.into_iter().enumerate() {
            items.push(VisibleItem {
                index,
                top: tops[index],
                item,
            });
        }
    } else {
        let range = ui::visible_range(scroll_rows, total_items, viewport_height, theme.row_height);
        for (index, item) in all.into_iter().enumerate() {
            if range.contains(&index) {
                items.push(VisibleItem {
                    index,
                    top: tops[index],
                    item,
                });
            }
        }
    }
    let data = state.data();
    let selected = state.selected_key.as_ref().and_then(|key| {
        data.and_then(|d| {
            d.entries
                .iter()
                .find(|entry| &issue_entry_key(entry) == key)
        })
    });
    let next_page_failure =
        data.and_then(|d| d.next_page_failed.as_ref().map(|_| s::NEXT_PAGE_FAILED));
    let list_error = data.and_then(|d| d.error.clone());
    let notice = list_error.as_ref().map(|error| s::showing_loaded(error));
    let failure = state
        .failed_message()
        .map(str::to_owned)
        .or_else(|| if data.is_none() { list_error } else { None });
    let retry_needed = failure.is_some() || notice.is_some();
    let retry_label = s::RETRY;
    ScreenView {
        layout,
        toolbar: toolbar(state),
        items,
        total_items,
        loading: state.loading_visible(),
        unsupported: state.unsupported_visible(),
        no_permission: state.denied_visible(),
        disconnected: state.disconnected_message().map(str::to_owned),
        every_project_hidden: state.every_project_hidden(),
        no_trackers: data.is_some_and(|d| d.trackers.is_empty()) && !state.every_project_hidden(),
        failure,
        next_page_failure,
        notice,
        updates_notice: data
            .filter(|d| d.new_updates > 0 && d.refreshing)
            .map(|d| s::new_updates(d.new_updates)),
        retry: retry_needed.then(|| Button {
            label: retry_label.to_owned(),
            aria_label: Some(retry_label.to_owned()),
            disabled: !state.can_read(),
            busy: false,
        }),
        select_issue_hint: selected.is_none().then_some(s::SELECT_ISSUE_FIRST),
        start_thread: selected.filter(|_| state.can_read()).map(|_| Button {
            label: s::START_THREAD.to_owned(),
            aria_label: Some(s::START_THREAD.to_owned()),
            disabled: false,
            busy: false,
        }),
        ghost_rows: if state.loading_visible()
            || data.is_some_and(|d| {
                d.answers_pending && (d.from_snapshot || !d.refreshing) && d.entries.is_empty()
            }) {
            6
        } else {
            0
        },
    }
}

pub fn visible_toolbar_buttons(state: &ScreenState) -> Vec<Button> {
    let view = toolbar(state);
    let mut buttons = vec![view.assigned, view.sort, view.filters];
    if let Some((tracker, _, _)) = view.tracker {
        buttons.push(tracker);
    }
    buttons.push(view.refresh);
    buttons
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Intent {
    FocusControl(usize),
    FocusRow(usize),
    ActivateControl,
    SelectRow(usize),
    StartThread(usize),
    Refresh,
    Back,
    Filter(FilterChange),
    OpenFilters,
    CloseFilters,
}
impl ToolbarControl {
    fn index(controls: &[ToolbarControl], wanted: ToolbarControl) -> usize {
        controls
            .iter()
            .position(|control| *control == wanted)
            .unwrap_or(0)
    }
}
pub fn handle_key(state: &ScreenState, key: &str) -> Option<Intent> {
    let controls = state.toolbar_controls();
    let rows = build_items(state)
        .iter()
        .filter(|item| matches!(item, ListItem::Row(_)))
        .count();
    match key {
        "ArrowDown" => {
            if rows > 0 {
                Some(Intent::FocusRow((state.focus_row + 1).min(rows - 1)))
            } else {
                None
            }
        }
        "ArrowUp" => {
            if rows > 0 {
                Some(Intent::FocusRow(state.focus_row.saturating_sub(1)))
            } else {
                None
            }
        }
        "Tab" => Some(Intent::FocusControl(
            (state.focus_toolbar + 1) % controls.len().max(1),
        )),
        "Shift+Tab" => Some(Intent::FocusControl(state.focus_toolbar.saturating_sub(1))),
        "Enter" => {
            if state.filter_menu_open {
                Some(Intent::ActivateControl)
            } else if rows > 0 {
                Some(Intent::SelectRow(state.focus_row.min(rows - 1)))
            } else {
                None
            }
        }
        "t" if rows > 0 => Some(Intent::StartThread(state.focus_row.min(rows - 1))),
        "r" => Some(Intent::Refresh),
        "f" => Some(if state.filter_menu_open {
            Intent::CloseFilters
        } else {
            Intent::OpenFilters
        }),
        "Escape" => Some(Intent::Back),
        _ => None,
    }
}
pub fn control_index(state: &ScreenState, control: ToolbarControl) -> usize {
    ToolbarControl::index(&state.toolbar_controls(), control)
}
pub fn focused_row_entry(state: &ScreenState) -> Option<IssueEntry> {
    let data = state.data()?;
    let viewer = state.viewer.as_deref();
    let filtered = filter_issues(
        &data.entries,
        &IssueListInput {
            state: state.search.status,
            who: state.search.who,
            labels: state.search.labels.clone(),
            assignee: state.search.assignee.clone(),
            host: None,
            q: state.search.q.clone(),
            sort: state.search.order.unwrap_or(Sort::Updated),
            exclude_project_ids: Vec::new(),
            project_id: state.search.project_id.clone(),
        },
        viewer,
    );
    filtered.get(state.focus_row).cloned()
}
/// Applies a keyboard intent through the same mutation boundary; returns the dispatched mutation.
pub fn activate_intent(
    state: &mut ScreenState,
    intent: Intent,
    callbacks: &mut dyn IssueListMutations,
) -> Option<Mutation> {
    let mutation = match intent {
        Intent::SelectRow(index) => {
            state.focus_row = index;
            focused_row_entry(state).map(|entry| Mutation::SelectIssue {
                key: issue_entry_key(&entry),
            })
        }
        Intent::StartThread(index) => {
            state.focus_row = index;
            focused_row_entry(state).map(|entry| Mutation::StartThread {
                entry_key: issue_entry_key(&entry),
            })
        }
        Intent::Refresh => Some(Mutation::Refresh),
        Intent::OpenFilters => {
            state.filter_menu_open = true;
            None
        }
        Intent::CloseFilters => {
            state.filter_menu_open = false;
            None
        }
        Intent::FocusControl(index) => {
            state.focus_toolbar = index;
            None
        }
        Intent::FocusRow(index) => {
            state.focus_row = index;
            None
        }
        Intent::Filter(change) => {
            reduce_filter_change(state, change);
            Some(Mutation::UpdateSearch {
                search: state.search.clone(),
            })
        }
        Intent::ActivateControl | Intent::Back => None,
    }?;
    if let Mutation::SelectIssue { key } = &mutation {
        state.selected_key = Some(key.clone());
    }
    let _ = dispatch(state, mutation.clone(), callbacks);
    Some(mutation)
}

pub fn load_more_mutation(environment_id: &str, host: &str) -> Mutation {
    Mutation::LoadMore {
        environment_id: environment_id.to_owned(),
        host: host.to_owned(),
    }
}
pub fn candidate_scopes(state: &ScreenState) -> Vec<CandidateScope> {
    let scoped_project = find_scoped_project(
        &state.projects,
        state.search.environment_id.as_deref(),
        state.search.project_id.as_deref(),
    );
    state
        .candidate_scopes
        .iter()
        .filter(|scope| {
            scoped_project.is_none_or(|project| {
                scope.environment_id == project.environment_id && scope.scope == project.id
            })
        })
        .cloned()
        .collect()
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "P9";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}
