//! What the list holds and how it is ordered (`pullRequestList.logic.ts`).

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};

use ortres_client::pull_request_query::{
    PullRequestChecksFilter, PullRequestDraftFilter, PullRequestReviewFilter,
    parse_pull_request_query,
};
use ortres_shared::date_parse::date_parse;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::screens::pull_requests::detail::model::{Actor, Label};
use crate::shell::route::Route;

/// How many pull requests one page asks for, and the most one read may hold.
pub const PAGE: usize = 10;
pub const MAX_PAGE: usize = 500;
/// `MATCHED_ELSEWHERE_SCORE`: the query is in nothing the row shows.
const MATCHED_ELSEWHERE: u32 = 10;

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Entry {
    pub provider: String,
    pub host: String,
    pub project_id: String,
    pub project_title: String,
    pub repository: String,
    pub number: u64,
    pub title: String,
    pub url: String,
    pub author: Option<Actor>,
    pub head_branch: String,
    pub base_branch: String,
    pub state: String,
    pub is_draft: bool,
    pub mergeability: Option<String>,
    pub additions: u64,
    pub deletions: u64,
    pub created_at: String,
    pub updated_at: String,
    pub viewer_review_requested: bool,
    pub assignees: Vec<Actor>,
    pub labels: Vec<Label>,
    pub review_decision: Option<String>,
    pub checks_state: Option<String>,
    pub visibility: Option<String>,
}

impl Entry {
    fn author_login(&self) -> &str {
        self.author.as_ref().map_or("", |it| it.login.as_str())
    }

    fn size(&self) -> u64 {
        self.additions + self.deletions
    }
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Provider {
    pub host: String,
    pub kind: String,
    pub configured: bool,
    pub detail: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectError {
    pub project_id: String,
    pub project_title: String,
    pub message: String,
    pub repository: Option<String>,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Poll {
    pub interval_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Answer {
    /// The signed-in login of each host.
    pub viewers: HashMap<String, String>,
    pub providers: Vec<Provider>,
    pub entries: Vec<Entry>,
    pub errors: Vec<ProjectError>,
    pub truncated: bool,
    pub next_cursors: Map<String, Value>,
    pub poll: Option<Poll>,
}

impl Answer {
    /// Adds the rows of the next page that are not held yet, newest first.
    pub fn append(&mut self, page: Self) {
        let held: HashSet<_> = self.entries.iter().map(|it| it.url.clone()).collect();
        let mut arrived: Vec<_> = page
            .entries
            .into_iter()
            .filter(|it| !held.contains(&it.url))
            .collect();
        arrived.sort_by(by_recency);
        self.entries.extend(arrived);
        self.truncated = page.truncated;
        self.next_cursors = page.next_cursors;
    }

    pub fn has_more(&self) -> bool {
        self.truncated || !self.next_cursors.is_empty()
    }

    /// Forgejo and Bitbucket lists do not tell whose review is asked.
    pub fn names_reviewers(&self) -> bool {
        let mut configured = self.providers.iter().filter(|it| it.configured).peekable();
        configured.peek().is_none()
            || configured.any(|it| !matches!(it.kind.as_str(), "forgejo" | "bitbucket"))
    }

    fn is_mine(&self, entry: &Entry) -> bool {
        self.viewers.get(&entry.host).is_some_and(|login| {
            let login = login.trim();
            !login.is_empty() && login.eq_ignore_ascii_case(entry.author_login().trim())
        })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Sort {
    #[default]
    Ready,
    Blocked,
    Updated,
    Newest,
    Oldest,
    Largest,
    Smallest,
}

impl Sort {
    pub const ALL: [(&'static str, Self); 7] = [
        ("ready", Self::Ready),
        ("blocked", Self::Blocked),
        ("updated", Self::Updated),
        ("newest", Self::Newest),
        ("oldest", Self::Oldest),
        ("largest", Self::Largest),
        ("smallest", Self::Smallest),
    ];

    pub fn parse(value: &str) -> Self {
        Self::ALL
            .iter()
            .find(|(name, _)| *name == value)
            .map_or(Self::Ready, |(_, sort)| *sort)
    }

    pub fn name(self) -> &'static str {
        Self::ALL
            .iter()
            .find(|(_, sort)| *sort == self)
            .map_or("ready", |(name, _)| *name)
    }
}

/// What the list is narrowed to, under the names the address of the web page uses.
#[derive(Clone, Debug, PartialEq)]
pub struct Search {
    pub state: String,
    pub involvement: String,
    pub sort: Sort,
    pub project: Option<String>,
    pub host: Option<String>,
    pub draft: Option<String>,
    pub review: Option<String>,
    pub checks: Option<String>,
    pub author: Option<String>,
    pub assigned_to: Option<String>,
    pub labels: Vec<String>,
    pub query: String,
}

impl Default for Search {
    fn default() -> Self {
        Self {
            state: "open".to_owned(),
            involvement: "all".to_owned(),
            sort: Sort::Ready,
            project: None,
            host: None,
            draft: None,
            review: None,
            checks: None,
            author: None,
            assigned_to: None,
            labels: Vec::new(),
            query: String::new(),
        }
    }
}

impl Search {
    pub fn from_route(route: &Route) -> Self {
        Self::read(|key| {
            route
                .query_value(key)
                .map(|value| value.trim_matches('"').to_owned())
                .filter(|value| !value.is_empty())
        })
    }

    /// The search a saved view holds.
    pub fn from_preferences(preferences: &Value) -> Self {
        Self::read(|key| {
            let value = preferences.get(key)?;
            let text = match value.as_str() {
                Some(text) => text.to_owned(),
                None if value.is_array() => value.to_string(),
                None => return None,
            };
            Some(text).filter(|text| !text.is_empty())
        })
    }

    /// What a saved view keeps of this search, the same for the same search.
    pub fn preferences(&self) -> Value {
        let mut labels = self.labels.clone();
        labels.sort();
        json!({
            "state": self.state,
            "involvement": self.involvement,
            "sort": self.sort.name(),
            "projectId": self.project,
            "host": self.host,
            "draft": self.draft,
            "review": self.review,
            "checks": self.checks,
            "author": self.author,
            "assignedTo": self.assigned_to,
            "labels": labels,
            "q": self.query,
        })
    }

    fn read(find: impl Fn(&str) -> Option<String>) -> Self {
        let one_of = |key: &str, known: &[&str]| find(key).filter(|it| known.contains(&&**it));
        let fresh = Self::default();
        Self {
            state: one_of("state", &["all", "open", "closed", "merged"]).unwrap_or(fresh.state),
            involvement: one_of("involvement", &["all", "reviewing", "authored"])
                .unwrap_or(fresh.involvement),
            sort: Sort::parse(&find("sort").unwrap_or_default()),
            project: find("projectId"),
            host: find("host"),
            draft: one_of("draft", &["only", "hide"]),
            review: one_of(
                "review",
                &[
                    "approved",
                    "changes-requested",
                    "review-required",
                    "none",
                    "undecided",
                ],
            ),
            checks: one_of("checks", &["passing", "failing"]),
            author: find("author"),
            assigned_to: find("assignedTo"),
            labels: find("labels")
                .and_then(|value| serde_json::from_str(&value).ok())
                .unwrap_or_default(),
            query: find("q").unwrap_or_default(),
        }
    }

    /// Without its filters; the project, the order and what was typed have their own controls.
    pub fn cleared(&self) -> Self {
        Self {
            sort: self.sort,
            project: self.project.clone(),
            query: self.query.clone(),
            ..Self::default()
        }
    }

    /// The typed words without the `label:`-like qualifiers between them.
    pub fn text(&self) -> String {
        parse_pull_request_query(self.query.trim()).text
    }

    fn filters(&self) -> Map<String, Value> {
        let mut filters = Map::new();
        let mut set = |key: &str, value: Option<Value>| {
            if let Some(value) = value {
                filters.insert(key.to_owned(), value);
            }
        };
        let typed = parse_pull_request_query(self.query.trim()).filters;
        let text = |value: &Option<String>| value.clone().map(Value::from);
        let draft = typed.draft.map(|it| match it {
            PullRequestDraftFilter::Only => json!("only"),
            PullRequestDraftFilter::Hide => json!("hide"),
        });
        let review = typed.review.map(|it| match it {
            PullRequestReviewFilter::Approved => json!("approved"),
            PullRequestReviewFilter::ChangesRequested => json!("changes-requested"),
            PullRequestReviewFilter::ReviewRequired => json!("review-required"),
            PullRequestReviewFilter::NoReview => json!("none"),
        });
        let checks = typed.checks.map(|it| match it {
            PullRequestChecksFilter::Passing => json!("passing"),
            PullRequestChecksFilter::Failing => json!("failing"),
        });
        let labels: Vec<_> = self.labels.iter().map(|label| vec![label]).collect();
        let labels = (!labels.is_empty()).then(|| json!(labels));
        set("draft", draft.or_else(|| text(&self.draft)));
        set("review", review.or_else(|| text(&self.review)));
        set("checks", checks.or_else(|| text(&self.checks)));
        set(
            "author",
            typed.author.map(Value::from).or(text(&self.author)),
        );
        set("assignee", text(&self.assigned_to));
        set("labels", typed.labels.map(|it| json!(it)).or(labels));
        set("excludedLabels", typed.excluded_labels.map(|it| json!(it)));
        filters
    }

    /// What `pullRequests.list` is asked for.
    pub fn payload(
        &self,
        involvement: &str,
        limit: usize,
        cursors: Option<&Map<String, Value>>,
    ) -> Value {
        let mut payload = json!({
            "state": self.state,
            "involvement": involvement,
            "limit": limit.clamp(1, MAX_PAGE),
        });
        let filters = self.filters();
        if !filters.is_empty() {
            payload["filters"] = Value::Object(filters);
        }
        let text: String = self.text().chars().take(200).collect();
        if !text.trim().is_empty() {
            payload["query"] = json!(text);
        }
        if let Some(project) = &self.project {
            payload["projectId"] = json!(project);
        }
        if let Some(host) = &self.host {
            payload["host"] = json!(host);
        }
        if let Some(cursors) = cursors {
            payload["cursors"] = Value::Object(cursors.clone());
        }
        payload
    }

    /// The viewer's own and requested pull requests are read on their own, to lead the list.
    pub fn wants_partitions(&self) -> bool {
        self.involvement == "all" && self.query.trim().is_empty()
    }
}

/// The filters above the list, one of which is in force unless the menu says something else.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Quick {
    All,
    NeedsMyReview,
    NeedsReview,
    ChangesRequested,
    Approved,
    Mine,
}

impl Quick {
    pub const ALL: [(&'static str, Self); 6] = [
        ("all", Self::All),
        ("needs-my-review", Self::NeedsMyReview),
        ("needs-review", Self::NeedsReview),
        ("changes-requested", Self::ChangesRequested),
        ("approved", Self::Approved),
        ("mine", Self::Mine),
    ];

    pub fn parse(name: &str) -> Option<Self> {
        let found = Self::ALL.iter().find(|(id, _)| *id == name);
        found.map(|(_, quick)| *quick)
    }

    pub fn name(self) -> &'static str {
        let found = Self::ALL.iter().find(|(_, quick)| *quick == self);
        found.map_or("all", |(id, _)| *id)
    }

    /// Involvement, review and draft, as the menu sets them.
    fn parts(self) -> (&'static str, Option<&'static str>, Option<&'static str>) {
        match self {
            Self::All => ("all", None, None),
            Self::NeedsMyReview => ("reviewing", None, Some("hide")),
            Self::NeedsReview => ("all", Some("undecided"), Some("hide")),
            Self::ChangesRequested => ("all", Some("changes-requested"), None),
            Self::Approved => ("all", Some("approved"), None),
            Self::Mine => ("authored", None, None),
        }
    }

    pub fn of(search: &Search) -> Option<Self> {
        let set = (
            search.involvement.as_str(),
            search.review.as_deref(),
            search.draft.as_deref(),
        );
        let found = Self::ALL.iter().find(|(_, quick)| quick.parts() == set);
        found.map(|(_, quick)| *quick)
    }

    pub fn apply(self, search: &mut Search) {
        let (involvement, review, draft) = self.parts();
        search.involvement = involvement.to_owned();
        search.review = review.map(str::to_owned);
        search.draft = draft.map(str::to_owned);
    }

    fn holds(self, entry: &Entry, answer: &Answer) -> bool {
        let decision = entry.review_decision.as_deref();
        match self {
            Self::All => true,
            Self::NeedsMyReview => !entry.is_draft,
            Self::NeedsReview => {
                !entry.is_draft && !matches!(decision, Some("approved" | "changes-requested"))
            }
            Self::ChangesRequested => decision == Some("changes-requested"),
            Self::Approved => decision == Some("approved"),
            Self::Mine => answer.is_mine(entry),
        }
    }
}

/// How many entries a filter has, and whether the host has more of them.
pub type Count = (usize, bool);

pub fn count_label(name: &str, count: Option<Count>) -> String {
    match count {
        Some((count, more)) => format!("{name} {count}{}", if more { "+" } else { "" }),
        None => name.to_owned(),
    }
}

/// The numbers that `answer` to `search` tells, without asking a host for them.
pub fn quick_counts(search: &Search, answer: &Answer) -> HashMap<Quick, Count> {
    let more = answer.has_more();
    let mut counts = HashMap::new();
    let Some(current) = Quick::of(search) else {
        return counts;
    };
    counts.insert(current, (answer.entries.len(), more));
    if current != Quick::All || more {
        return counts;
    }
    let all =
        |tells: fn(&Entry, &Answer) -> bool| answer.entries.iter().all(|it| tells(it, answer));
    let count = |quick: Quick| {
        let held = answer.entries.iter().filter(|it| quick.holds(it, answer));
        (held.count(), false)
    };
    // Another host does not summarise reviews, and its rows are not judged on them.
    if all(|entry, _| matches!(entry.provider.as_str(), "github" | "gitlab")) {
        for quick in [Quick::NeedsReview, Quick::ChangesRequested, Quick::Approved] {
            counts.insert(quick, count(quick));
        }
    }
    if all(|entry, answer| answer.viewers.contains_key(&entry.host)) {
        counts.insert(Quick::Mine, count(Quick::Mine));
    }
    counts
}

/// The number for [`Quick::NeedsMyReview`] from the page of requested reviews.
pub fn reviewing_count(page: &Answer) -> Count {
    let held = page
        .entries
        .iter()
        .filter(|it| Quick::NeedsMyReview.holds(it, page));
    (held.count(), page.has_more())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Authored,
    ReviewRequested,
    Others,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub role: Role,
    pub entries: Vec<Entry>,
}

fn newest_first(left: Option<i64>, right: Option<i64>) -> Ordering {
    match (left, right) {
        (Some(left), Some(right)) => right.cmp(&left),
        (left, right) => left.is_none().cmp(&right.is_none()),
    }
}

pub fn by_recency(left: &Entry, right: &Entry) -> Ordering {
    newest_first(date_parse(&left.updated_at), date_parse(&right.updated_at))
}

/// The viewer's own first, then what waits for their review, then the rest.
pub fn group(answer: &Answer, authored: &[Entry], reviewing: &[Entry]) -> Vec<Group> {
    let mut mine: BTreeMap<String, Entry> = BTreeMap::new();
    let mut waiting: BTreeMap<String, Entry> = BTreeMap::new();
    for entry in authored {
        mine.insert(entry.url.clone(), entry.clone());
    }
    for entry in reviewing {
        if !mine.contains_key(&entry.url) {
            waiting.insert(entry.url.clone(), entry.clone());
        }
    }
    let mut others = Vec::new();
    for entry in &answer.entries {
        let place = if mine.contains_key(&entry.url) || answer.is_mine(entry) {
            &mut mine
        } else if waiting.contains_key(&entry.url) || entry.viewer_review_requested {
            &mut waiting
        } else {
            others.push(entry.clone());
            continue;
        };
        place.insert(entry.url.clone(), entry.clone());
    }
    let sorted = |held: BTreeMap<String, Entry>| {
        let mut entries: Vec<_> = held.into_values().collect();
        entries.sort_by(by_recency);
        entries
    };
    [
        (Role::Authored, sorted(mine)),
        (Role::ReviewRequested, sorted(waiting)),
        (Role::Others, others),
    ]
    .into_iter()
    .filter(|(_, entries)| !entries.is_empty())
    .map(|(role, entries)| Group { role, entries })
    .collect()
}

fn ready_tier(entry: &Entry) -> u8 {
    let passing = entry.checks_state.as_deref() == Some("passing");
    if entry.mergeability.as_deref() == Some("conflicting") {
        4
    } else if entry.state != "open" {
        3
    } else if entry.is_draft || !passing {
        2
    } else if entry.review_decision.as_deref() == Some("approved") {
        0
    } else {
        1
    }
}

fn blocked_tier(entry: &Entry) -> u8 {
    let checks = entry.checks_state.as_deref();
    let review = entry.review_decision.as_deref();
    if entry.state != "open" {
        6
    } else if entry.mergeability.as_deref() == Some("conflicting") {
        0
    } else if review == Some("changes-requested") {
        1
    } else if checks == Some("failing") {
        2
    } else if entry.is_draft {
        3
    } else if checks == Some("passing") && review == Some("approved") {
        5
    } else {
        4
    }
}

/// Rows whose size nobody measured come last, whichever end is asked for first.
fn by_size(left: &Entry, right: &Entry, largest: bool) -> Ordering {
    let measured = (right.size() > 0).cmp(&(left.size() > 0));
    let sized = left.size().cmp(&right.size());
    measured.then(if largest { sized.reverse() } else { sized })
}

pub fn sort_groups(groups: &mut [Group], search: &Search) {
    let searching = !search.text().trim().is_empty();
    for group in groups {
        let entries = &mut group.entries;
        match search.sort {
            Sort::Updated => {}
            Sort::Ready | Sort::Blocked if searching => {}
            Sort::Ready => entries.sort_by(|left, right| {
                ready_tier(left)
                    .cmp(&ready_tier(right))
                    .then_with(|| by_size(left, right, false))
                    .then_with(|| by_recency(left, right))
            }),
            Sort::Blocked => {
                let authored = match group.role {
                    Role::Authored => true,
                    Role::ReviewRequested => false,
                    Role::Others if search.involvement == "all" => continue,
                    Role::Others => search.involvement == "authored",
                };
                let tier = |entry: &Entry| {
                    if authored {
                        blocked_tier(entry)
                    } else {
                        u8::from(entry.state != "open")
                    }
                };
                entries.sort_by(|left, right| {
                    tier(left)
                        .cmp(&tier(right))
                        .then_with(|| by_recency(left, right))
                });
            }
            Sort::Newest | Sort::Oldest => entries.sort_by(|left, right| {
                let created = |entry: &Entry| date_parse(&entry.created_at);
                let (left_at, right_at) = (created(left), created(right));
                let dated = match (left_at, right_at) {
                    (Some(left), Some(right)) if search.sort == Sort::Oldest => left.cmp(&right),
                    _ => newest_first(left_at, right_at),
                };
                dated.then_with(|| by_recency(left, right))
            }),
            Sort::Largest | Sort::Smallest => entries.sort_by(|left, right| {
                by_size(left, right, search.sort == Sort::Largest)
                    .then_with(|| by_recency(left, right))
            }),
        }
    }
}

pub fn match_score(entry: &Entry, query: &str) -> u32 {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return 0;
    }
    if entry.number.to_string() == needle.trim_start_matches('#') {
        return 100;
    }
    let title = entry.title.to_lowercase();
    let terms: Vec<_> = needle.split_whitespace().collect();
    if title == needle {
        90
    } else if title.contains(&needle) {
        80
    } else if terms.len() > 1 && terms.iter().all(|term| title.contains(term)) {
        70
    } else if entry.head_branch.to_lowercase().contains(&needle) {
        60
    } else if entry.author_login().to_lowercase().contains(&needle) {
        50
    } else if entry.repository.to_lowercase().contains(&needle) {
        40
    } else if terms.iter().any(|term| title.contains(term)) {
        30
    } else {
        MATCHED_ELSEWHERE
    }
}

/// The host found it by something the row does not show.
pub fn matched_elsewhere(entry: &Entry, query: &str) -> bool {
    !query.trim().is_empty() && match_score(entry, query) <= MATCHED_ELSEWHERE
}

pub fn rank(entries: &mut [Entry], query: &str) {
    if query.trim().is_empty() {
        return;
    }
    entries.sort_by(|left, right| {
        match_score(right, query)
            .cmp(&match_score(left, query))
            .then_with(|| by_recency(left, right))
    });
}

/// The people and labels of `entries`, the most used first.
pub fn authors(entries: &[Entry]) -> Vec<String> {
    counted_names(
        entries
            .iter()
            .filter_map(|it| it.author.as_ref())
            .map(|it| &it.login),
    )
}

pub fn labels(entries: &[Entry]) -> Vec<String> {
    counted_names(entries.iter().flat_map(|it| &it.labels).map(|it| &it.name))
}

pub fn assignees(entries: &[Entry]) -> Vec<String> {
    let mut names = counted_names(
        entries
            .iter()
            .flat_map(|it| &it.assignees)
            .map(|it| &it.login),
    );
    names.sort_by_key(|name| name.to_lowercase());
    names
}

fn counted_names<'a>(names: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut held: BTreeMap<String, (usize, &String)> = BTreeMap::new();
    for name in names.filter(|name| !name.trim().is_empty()) {
        held.entry(name.trim().to_lowercase())
            .or_insert((0, name))
            .0 += 1;
    }
    let mut held: Vec<_> = held.into_values().collect();
    held.sort_by_key(|left| std::cmp::Reverse(left.0));
    held.into_iter().map(|(_, name)| name.clone()).collect()
}
