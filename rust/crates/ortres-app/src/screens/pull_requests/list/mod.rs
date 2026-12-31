//! Pull requests list and filters. Model and rules ported from the web list logic.
//! Copy is verbatim from PullRequestsPage/PullRequestListFilters/PullRequestListEmptyState.
//! Rendering will use crate::theme and crate::ui once the base native app lands.

pub mod strings;

use serde::{Deserialize, Serialize};

const HOSTED_CHOICE_ROOM: usize = 15;
const FIRST_PAGE: usize = 50;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Actor {
    pub login: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub avatar_url: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Label {
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: String,
    pub environment_id: String,
    pub host: String,
    pub repository: String,
    pub number: u64,
    pub title: String,
    pub state: String,
    #[serde(default)]
    pub is_draft: bool,
    #[serde(default)]
    pub author: Option<Actor>,
    #[serde(default)]
    pub assignees: Vec<String>,
    #[serde(default)]
    pub labels: Vec<Label>,
    #[serde(default)]
    pub checks: Option<String>,
    #[serde(default)]
    pub review_decision: Option<String>,
    #[serde(default)]
    pub involvement: String,
    #[serde(default)]
    pub updated_at: String,
    #[serde(default)]
    pub additions: Option<u64>,
    #[serde(default)]
    pub deletions: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Viewers {
    #[serde(default)]
    pub logins: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Host {
    pub host: String,
    pub environment_id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub unavailable: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectError {
    pub environment_id: String,
    #[serde(default)]
    pub project_id: String,
    #[serde(default)]
    pub project_title: String,
    #[serde(default)]
    pub repository: Option<String>,
    pub reason: String,
    #[serde(default)]
    pub message: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Cursors {
    #[serde(default)]
    pub next: Option<String>,
    #[serde(default)]
    pub loaded: usize,
    #[serde(default)]
    pub total: usize,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct Filters {
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub draft: String,
    #[serde(default)]
    pub review: String,
    #[serde(default)]
    pub checks: String,
    #[serde(default)]
    pub involvement: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub server: String,
    #[serde(default)]
    pub project: String,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub labels: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct SavedView {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub filters: Filters,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Fixture {
    pub connection: String,
    #[serde(default)]
    pub can_read: bool,
    #[serde(default)]
    pub has_projects: bool,
    #[serde(default)]
    pub project_title: String,
    #[serde(default)]
    pub viewers: Viewers,
    #[serde(default)]
    pub hosts: Vec<Host>,
    #[serde(default)]
    pub saved_views: Vec<SavedView>,
    #[serde(default)]
    pub entries: Vec<Entry>,
    #[serde(default)]
    pub errors: Vec<ProjectError>,
    #[serde(default)]
    pub cursors: Cursors,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ListState {
    Loading,
    Ready,
    Failed(String),
    Disconnected,
    NoPermission,
    NoProjects,
    RepositoryAccessRequired { repository: String },
    ScopedError(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Availability {
    Loading,
    Ready,
    Failed(String),
    Disconnected,
    NoPermission,
    Empty,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub key: String,
    pub title: String,
    pub repository: String,
    pub number: u64,
    pub state: String,
    pub is_draft: bool,
    pub labels: Vec<Label>,
    pub checks: Option<String>,
    pub review_decision: Option<String>,
    pub assigned_to: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub key: &'static str,
    pub label: &'static str,
    pub rows: Vec<Row>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorFacet {
    pub actor: Actor,
    pub count: usize,
    pub merged_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LabelFacet {
    pub label: Label,
    pub count: usize,
}

/// User intent from the screen; all server calls and navigation go through the caller.
pub trait Callbacks {
    fn refresh(&mut self);
    fn load_more(&mut self, cursor: String);
    fn retry(&mut self);
    fn open(&mut self, key: String);
    fn add_project(&mut self);
    fn check_access(&mut self);
    fn search_authors(&mut self, query: String);
    fn search_labels(&mut self, query: String);
    fn save_view(&mut self, label: String, filters: Filters);
    fn delete_view(&mut self, id: String);
}

#[derive(Clone, Debug)]
pub struct Screen {
    pub fixture: Fixture,
    pub query: String,
    pub filters: Filters,
    pub active_view: Option<String>,
    pub held: Vec<Entry>,
    pub held_error: Option<String>,
    pub loading_more: bool,
    pub updating: bool,
    pub selected: Option<String>,
    pub hosted_authors: Vec<Actor>,
    pub hosted_labels: Vec<Label>,
    pub visible_limit: usize,
}

impl Screen {
    pub fn new(fixture: Fixture) -> Self {
        Self {
            fixture,
            query: String::new(),
            filters: Filters::default(),
            active_view: None,
            held: Vec::new(),
            held_error: None,
            loading_more: false,
            updating: false,
            selected: None,
            hosted_authors: Vec::new(),
            hosted_labels: Vec::new(),
            visible_limit: FIRST_PAGE,
        }
    }

    pub fn set_query(&mut self, query: impl Into<String>) {
        self.query = query.into();
        self.visible_limit = FIRST_PAGE;
    }

    pub fn set_filters(&mut self, filters: Filters) {
        self.filters = filters;
        self.active_view = None;
        self.visible_limit = FIRST_PAGE;
    }

    pub fn clear_filters(&mut self) {
        self.filters = Filters::default();
        self.visible_limit = FIRST_PAGE;
    }

    pub fn clear_search(&mut self) {
        self.set_query("");
    }

    pub fn apply_view(&mut self, id: &str) {
        if let Some(view) = self.fixture.saved_views.iter().find(|v| v.id == id) {
            self.filters = view.filters.clone();
            self.active_view = Some(id.to_owned());
            self.visible_limit = FIRST_PAGE;
        }
    }

    pub fn select(&mut self, key: Option<String>) {
        self.selected = key;
    }

    pub fn apply_page(&mut self, mut page: Vec<Entry>, next: Option<String>) {
        let mut known: Vec<Entry> = std::mem::take(&mut self.fixture.entries);
        for entry in page.drain(..) {
            let key = entry_key(&entry);
            if let Some(pos) = known.iter().position(|e| entry_key(e) == key) {
                known[pos] = entry;
            } else {
                known.push(entry);
            }
        }
        self.fixture.entries = known;
        self.fixture.cursors.next = next;
        self.loading_more = false;
        self.updating = false;
    }

    pub fn merge_delta(&mut self, delta: Vec<Entry>) {
        for entry in delta {
            let key = entry_key(&entry);
            match self
                .fixture
                .entries
                .iter_mut()
                .find(|e| entry_key(e) == key)
            {
                Some(existing) => *existing = entry,
                None => self.fixture.entries.push(entry),
            }
        }
        self.updating = false;
    }

    /// Keep the last good rows when a refresh fails.
    pub fn fail_refresh(&mut self, error: impl Into<String>) {
        self.updating = false;
        if self.fixture.entries.is_empty() {
            self.fixture.connection = "failed".into();
        } else {
            self.held = self.fixture.entries.clone();
            self.held_error = Some(error.into());
        }
    }

    pub fn availability(&self) -> Availability {
        if self.fixture.connection == "disconnected" {
            return Availability::Disconnected;
        }
        if !self.fixture.can_read {
            return Availability::NoPermission;
        }
        if !self.fixture.has_projects {
            return Availability::Empty;
        }
        if self.fixture.connection == "loading" {
            return Availability::Loading;
        }
        if self.fixture.connection == "failed" {
            return Availability::Failed(
                self.held_error
                    .clone()
                    .unwrap_or_else(|| strings::PULL_REQUESTS_UNAVAILABLE.to_owned()),
            );
        }
        Availability::Ready
    }

    pub fn list_state(&self) -> ListState {
        if self.fixture.connection == "disconnected" {
            return ListState::Disconnected;
        }
        if !self.fixture.can_read {
            return ListState::NoPermission;
        }
        if !self.fixture.has_projects {
            return ListState::NoProjects;
        }
        if self.fixture.connection == "loading" {
            return ListState::Loading;
        }
        if self.fixture.connection == "failed" {
            return ListState::Failed(
                self.held_error
                    .clone()
                    .unwrap_or_else(|| strings::PULL_REQUESTS_UNAVAILABLE.to_owned()),
            );
        }
        if let Some(access) = repository_access_required(&self.fixture.errors, &self.filters) {
            return ListState::RepositoryAccessRequired { repository: access };
        }
        if let Some(error) = scoped_error(&self.fixture.errors, &self.filters) {
            return ListState::ScopedError(error.message.clone());
        }
        ListState::Ready
    }

    pub fn author_facets(&self) -> Vec<AuthorFacet> {
        collect_author_facets(&self.fixture.entries, &self.filters.state)
    }

    pub fn label_facets(&self) -> Vec<LabelFacet> {
        collect_label_facets(&self.fixture.entries, &self.filters.state)
    }

    pub fn author_choices(&self) -> Vec<AuthorFacet> {
        author_choices(&self.author_facets(), &self.hosted_authors, &self.query)
    }

    pub fn label_choices(&self) -> Vec<LabelFacet> {
        let needle = self.query.trim().to_lowercase();
        self.label_facets()
            .into_iter()
            .filter(|f| needle.is_empty() || f.label.name.to_lowercase().contains(&needle))
            .chain(
                self.hosted_labels
                    .iter()
                    .filter(|l| {
                        needle.is_empty()
                            || (l.name.to_lowercase().contains(&needle)
                                && !self
                                    .fixture
                                    .entries
                                    .iter()
                                    .flat_map(|e| e.labels.iter())
                                    .any(|x| x.name.eq_ignore_ascii_case(&l.name)))
                    })
                    .map(|label| LabelFacet {
                        label: label.clone(),
                        count: 0,
                    }),
            )
            .collect()
    }

    pub fn visible_rows(&self) -> Vec<Row> {
        if matches!(self.list_state(), ListState::Loading) {
            return Vec::new();
        }
        self.groups()
            .into_iter()
            .flat_map(|group| group.rows)
            .take(self.visible_limit)
            .collect()
    }

    pub fn groups(&self) -> Vec<Group> {
        let viewers = &self.viewers_scope(&self.fixture.viewers);
        let narrowed: Vec<&Entry> = self
            .fixture
            .entries
            .iter()
            .filter(|e| {
                matches_involvement(e, viewers, &self.filters.involvement)
                    && matches_filters(e, &self.filters)
                    && matches_query(e, &self.query)
            })
            .collect();
        if !self.filters.involvement.is_empty() && self.filters.involvement != "all" {
            return vec![Group {
                key: "others",
                label: "",
                rows: narrowed.into_iter().map(row).collect(),
            }];
        }
        let mut groups = vec![
            Group {
                key: "reviewRequested",
                label: strings::REVIEW_REQUESTED,
                rows: Vec::new(),
            },
            Group {
                key: "authored",
                label: strings::AUTHORED,
                rows: Vec::new(),
            },
            Group {
                key: "others",
                label: strings::OTHERS,
                rows: Vec::new(),
            },
        ];
        for entry in narrowed {
            let index = if entry.involvement == "review-requested" {
                0
            } else if entry.involvement == "authored" {
                1
            } else {
                2
            };
            groups[index].rows.push(row(entry));
        }
        groups.retain(|group| !group.rows.is_empty());
        groups
    }

    pub fn empty_copy(&self) -> Option<(&'static str, &'static str, bool)> {
        if matches!(self.list_state(), ListState::Ready)
            && self.groups().iter().all(|g| g.rows.is_empty())
        {
            let filtered = !self.query.trim().is_empty() || has_local_filters(&self.filters);
            if filtered {
                return Some((
                    strings::NO_PULL_REQUESTS_MATCH,
                    strings::NO_MATCH_DESCRIPTION,
                    true,
                ));
            }
            return Some((
                strings::NO_OPEN_PULL_REQUESTS,
                strings::NO_OPEN_DESCRIPTION,
                false,
            ));
        }
        None
    }

    pub fn footer(&self) -> Option<&'static str> {
        if matches!(self.list_state(), ListState::Loading)
            || matches!(
                self.list_state(),
                ListState::Failed(_) | ListState::Disconnected | ListState::NoPermission
            )
            || self.groups().iter().all(|g| g.rows.is_empty())
        {
            return None;
        }
        if self.updating {
            return Some(strings::UPDATING_PULL_REQUESTS);
        }
        if self.loading_more {
            return Some(strings::LOADING_MORE);
        }
        if self.fixture.cursors.next.is_some() {
            if self.fixture.cursors.loaded < self.visible_limit {
                return Some(strings::NARROW_SEARCH);
            }
            return Some(strings::LOAD_MORE);
        }
        Some(strings::ALL_LOADED)
    }

    pub fn load_more(&mut self, callbacks: &mut dyn Callbacks) {
        if self.loading_more {
            return;
        }
        if self.visible_limit < self.fixture.cursors.loaded {
            self.visible_limit += FIRST_PAGE;
            return;
        }
        if let Some(cursor) = self.fixture.cursors.next.clone() {
            self.loading_more = true;
            callbacks.load_more(cursor);
        }
    }

    pub fn refresh(&mut self, callbacks: &mut dyn Callbacks) {
        if !self.updating {
            self.updating = true;
            callbacks.refresh();
        }
    }

    fn viewers_scope(&self, viewers: &Viewers) -> String {
        if viewers.logins.is_empty() {
            return String::new();
        }
        viewers.logins.join(",")
    }
}

pub fn entry_key(entry: &Entry) -> String {
    format!(
        "{} {} {}",
        entry.environment_id,
        entry.host,
        entry.repository.to_lowercase()
    ) + &format!("#{}", entry.number)
}

pub fn pull_request_label_color(color: Option<&str>) -> Option<String> {
    let hex = color?.trim().trim_start_matches('#');
    if hex.len() == 6 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(format!("#{}", hex.to_lowercase()))
    } else {
        None
    }
}

pub fn has_local_filters(filters: &Filters) -> bool {
    !filters.state.trim().is_empty()
        || !filters.draft.trim().is_empty()
        || !filters.review.trim().is_empty()
        || !filters.checks.trim().is_empty()
        || !filters.host.trim().is_empty()
        || !filters.server.trim().is_empty()
        || !filters.project.trim().is_empty()
        || filters.author.is_some()
        || !filters.labels.is_empty()
}

pub fn matches_query(entry: &Entry, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    let bare = query.strip_prefix('#').unwrap_or(&query);
    if let Ok(number) = bare.parse::<u64>()
        && entry.number == number
    {
        return true;
    }
    if let Some(label) = query.strip_prefix("label:") {
        return entry
            .labels
            .iter()
            .any(|l| l.name.to_lowercase().contains(label.trim()));
    }
    entry.title.to_lowercase().contains(&query)
        || entry.repository.to_lowercase().contains(&query)
        || entry.number.to_string() == bare
        || entry
            .author
            .as_ref()
            .is_some_and(|a| a.login.to_lowercase().contains(&query))
}

pub fn matches_filters(entry: &Entry, filters: &Filters) -> bool {
    let state = filters.state.trim();
    if !state.is_empty() && state != "all" && entry.state != state {
        return false;
    }
    if filters.draft == "only" && !entry.is_draft {
        return false;
    }
    if filters.draft == "hide" && entry.is_draft {
        return false;
    }
    let review = filters.review.trim();
    if !review.is_empty()
        && review != "all"
        && entry.review_decision.as_deref().unwrap_or("none") != review
    {
        return false;
    }
    let checks = filters.checks.trim();
    if !checks.is_empty() && checks != "all" && entry.checks.as_deref().unwrap_or("none") != checks
    {
        return false;
    }
    if !filters.host.is_empty() && entry.host != filters.host {
        return false;
    }
    if !filters.server.is_empty() && entry.environment_id != filters.server {
        return false;
    }
    if !filters.project.is_empty() && entry.repository != filters.project {
        return false;
    }
    if let Some(author) = &filters.author
        && !entry
            .author
            .as_ref()
            .is_some_and(|a| a.login.eq_ignore_ascii_case(author))
    {
        return false;
    }
    filters.labels.iter().all(|label| {
        entry
            .labels
            .iter()
            .any(|l| l.name.eq_ignore_ascii_case(label))
    })
}

pub fn matches_involvement(entry: &Entry, viewer: &str, involvement: &str) -> bool {
    match involvement {
        "" | "all" => true,
        "authored" => entry.author.as_ref().is_some_and(|a| {
            viewer
                .split(',')
                .any(|v| a.login.eq_ignore_ascii_case(v.trim()))
        }),
        "review-requested" => entry.involvement == "review-requested",
        "others" => entry.involvement != "review-requested" && entry.involvement != "authored",
        _ => true,
    }
}

pub fn collect_author_facets(entries: &[Entry], state: &str) -> Vec<AuthorFacet> {
    let mut facets: Vec<AuthorFacet> = Vec::new();
    for entry in entries {
        let Some(author) = &entry.author else {
            continue;
        };
        let in_state = state.is_empty() || state == "all" || entry.state == state;
        let key = author.login.trim().to_lowercase();
        if key.is_empty() {
            continue;
        }
        let index = facets
            .iter()
            .position(|facet| facet.actor.login.to_lowercase() == key)
            .unwrap_or_else(|| {
                facets.push(AuthorFacet {
                    actor: author.clone(),
                    count: 0,
                    merged_count: 0,
                });
                facets.len() - 1
            });
        let facet = &mut facets[index];
        if in_state {
            facet.count += 1;
        }
        if entry.state == "merged" {
            facet.merged_count += 1;
        }
    }
    facets.retain(|f| f.count > 0);
    facets.sort_by(|a, b| {
        b.merged_count
            .cmp(&a.merged_count)
            .then_with(|| b.count.cmp(&a.count))
            .then_with(|| {
                a.actor
                    .login
                    .to_lowercase()
                    .cmp(&b.actor.login.to_lowercase())
            })
    });
    facets
}

pub fn collect_label_facets(entries: &[Entry], state: &str) -> Vec<LabelFacet> {
    let mut facets: Vec<LabelFacet> = Vec::new();
    for entry in entries {
        if !(state.is_empty() || state == "all" || entry.state == state) {
            continue;
        }
        for label in &entry.labels {
            let key = label.name.trim().to_lowercase();
            if key.is_empty() {
                continue;
            }
            match facets
                .iter_mut()
                .find(|f| f.label.name.to_lowercase() == key)
            {
                Some(facet) => facet.count += 1,
                None => facets.push(LabelFacet {
                    label: label.clone(),
                    count: 1,
                }),
            }
        }
    }
    facets.sort_by(|a, b| {
        b.count.cmp(&a.count).then_with(|| {
            a.label
                .name
                .to_lowercase()
                .cmp(&b.label.name.to_lowercase())
        })
    });
    facets
}

pub fn author_choices(facets: &[AuthorFacet], hosted: &[Actor], query: &str) -> Vec<AuthorFacet> {
    let needle = query.trim().to_lowercase();
    let loaded: Vec<AuthorFacet> = facets
        .iter()
        .filter(|f| {
            needle.is_empty()
                || f.actor.login.to_lowercase().contains(&needle)
                || f.actor
                    .name
                    .as_ref()
                    .is_some_and(|n| n.to_lowercase().contains(&needle))
        })
        .cloned()
        .collect();
    let seen: Vec<String> = loaded
        .iter()
        .map(|f| f.actor.login.to_lowercase())
        .collect();
    let added: Vec<AuthorFacet> = hosted
        .iter()
        .filter(|a| !seen.contains(&a.login.to_lowercase()))
        .map(|actor| AuthorFacet {
            actor: actor.clone(),
            count: 0,
            merged_count: 0,
        })
        .collect();
    let room = HOSTED_CHOICE_ROOM.min(loaded.len());
    [loaded[..room].to_vec(), added, loaded[room..].to_vec()].concat()
}

pub fn repository_access_required(errors: &[ProjectError], filters: &Filters) -> Option<String> {
    if filters.project.is_empty() {
        return None;
    }
    errors
        .iter()
        .find(|e| {
            e.project_id == filters.project
                && e.reason == "repository-not-authorized"
                && (filters.server.is_empty() || e.environment_id == filters.server)
        })
        .map(|e| {
            e.repository
                .clone()
                .unwrap_or_else(|| e.project_title.clone())
        })
}

pub fn scoped_error<'a>(errors: &'a [ProjectError], filters: &Filters) -> Option<&'a ProjectError> {
    if filters.project.is_empty() {
        return None;
    }
    errors.iter().find(|e| {
        e.project_id == filters.project
            && e.reason != "repository-not-authorized"
            && (filters.server.is_empty() || e.environment_id == filters.server)
    })
}

pub fn row(entry: &Entry) -> Row {
    Row {
        key: entry_key(entry),
        title: entry.title.clone(),
        repository: entry.repository.clone(),
        number: entry.number,
        state: entry.state.clone(),
        is_draft: entry.is_draft,
        labels: entry
            .labels
            .iter()
            .map(|l| Label {
                name: l.name.clone(),
                color: pull_request_label_color(l.color.as_deref()),
            })
            .collect(),
        checks: entry.checks.clone(),
        review_decision: entry.review_decision.clone(),
        assigned_to: entry.assignees.clone(),
    }
}

#[expect(
    clippy::expect_used,
    reason = "the recorded file is part of the program"
)]
pub fn load_fixture() -> Fixture {
    serde_json::from_str(include_str!("fixture.json")).expect("valid pull request list fixture")
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "P3";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

#[cfg(test)]
mod tests;
