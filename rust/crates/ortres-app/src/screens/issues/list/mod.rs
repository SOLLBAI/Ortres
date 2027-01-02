//! The issues of every project (`apps/web/src/components/issue/IssuesPage.tsx`).

pub mod strings;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::Icon;
use gpui_kit::component::input::{Escape, InputEvent, InputState};
use gpui_kit::*;
use ortres_client::issue_list::{
    HeldIssuePage, IssueGroup, IssueListSort, continue_issue_page, group_issues, hold_issue_pages,
    issue_cursors_for_host, issue_tracker_key,
};
use serde_json::{Value, json};

use super::detail::{IssueScreen, Written};
use super::model::{Issue, IssueRef, tracker_name};
use crate::live::{self, Live};
use crate::screens::pull_requests::detail::model::{readable_failure, relative_time};
use crate::screens::pull_requests::detail::parts::{hinted, icon};
use crate::screens::pull_requests::detail::{Loaded, allowed, now_ms};
use crate::screens::pull_requests::list::model::Count;
use crate::screens::pull_requests::list::parts::{
    self, Chip, Choice, Close, Edges, Filter, Pick, Project, RowLines, ViewTab,
};
use crate::screens::pull_requests::timeline::TabList;
use crate::shell::Shell;
use crate::shell::route::Route;
use crate::theme::Theme;
use crate::ui::input::input_state;
use crate::ui::{
    Alert, AlertVariant, Button, ButtonSize, ButtonVariant, Empty, EmptyMediaVariant, Failed,
    IconButton, InputField, InputSize,
};
use strings as copy;

pub const SCREEN_ID: &str = "P9";
pub const IMPLEMENTED: bool = true;

const LIST: &str = "issues.list";
const PAGE: usize = 30;
/// How many opened issues keep what was typed in them.
const OPENED: usize = 5;
const SEARCH_WAIT: Duration = Duration::from_millis(300);
const POLL_MS: u64 = 45_000;
/// `ortres_client::issue_list` holds one page per server; this app reads one server.
const SERVER: &str = "active";
/// The choice "me" of the people, apart from any login.
const ME: &str = "@me";

pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    let theme = shell.theme().clone();
    let search = Search::opening(shell.route(), cx);
    let key = format!("{SCREEN_ID}:{}", shell.route().search());
    let remembered = shell.route().search().is_empty() && search.who != "all";
    shell.view("main", key, window, cx, |window, cx| {
        let mut list = IssueList::live(theme, search, window, cx);
        list.remembered = remembered;
        list
    })
}

/// The tabs above the list: the state and the involvement they set.
const TABS: [(&str, &str, &str, &str); 4] = [
    ("open", copy::OPEN, "open", "all"),
    ("assigned", copy::ASSIGNED_TO_ME, "open", "assigned"),
    ("authored", copy::OPENED_BY_ME, "open", "authored"),
    ("closed", copy::CLOSED, "closed", "all"),
];

/// The hidden projects, the order and the tab, which come back on the next visit. A
/// filter of the menu does not: it would hide new work without saying so
/// (`issueListPreferences.ts`).
const PREFERENCE: &str = "t3.issues.preferences";

/// What the list is narrowed to, under the names the address of the web page uses.
#[derive(Clone, Debug, PartialEq)]
pub struct Search {
    pub status: String,
    pub who: String,
    pub created_first: bool,
    pub project: Option<String>,
    pub hidden: Vec<String>,
    pub host: Option<String>,
    pub labels: Vec<String>,
    pub assignee: Option<String>,
    pub query: String,
}

impl Default for Search {
    fn default() -> Self {
        Self {
            status: "open".to_owned(),
            who: "all".to_owned(),
            created_first: false,
            project: None,
            hidden: Vec::new(),
            host: None,
            labels: Vec::new(),
            assignee: None,
            query: String::new(),
        }
    }
}

impl Search {
    pub fn from_route(route: &Route) -> Self {
        let find = |key: &str| {
            route
                .query_value(key)
                .map(|value| value.trim_matches('"').to_owned())
                .filter(|value| !value.is_empty())
        };
        let one_of = |key: &str, known: &[&str]| find(key).filter(|it| known.contains(&&**it));
        let fresh = Self::default();
        Self {
            status: one_of("status", &["all", "open", "closed"]).unwrap_or(fresh.status),
            who: one_of("who", &["all", "assigned", "authored", "mentioned"]).unwrap_or(fresh.who),
            created_first: find("order").as_deref() == Some("created"),
            project: find("projectId"),
            hidden: Vec::new(),
            host: find("host"),
            labels: find("label")
                .and_then(|value| serde_json::from_str(&value).ok())
                .unwrap_or_default(),
            assignee: find("assignee"),
            query: find("q").unwrap_or_default(),
        }
    }

    /// The route's search, or what is remembered when the route names nothing.
    fn opening(route: &Route, cx: &App) -> Self {
        let mut search = Self::from_route(route);
        if !route.search().is_empty() {
            return search;
        }
        let held = Live::get(cx).and_then(|live| live.preferences().values().get(PREFERENCE));
        if let Some(held) = held {
            search.hidden = serde_json::from_value(held["hidden"].clone()).unwrap_or_default();
            search.created_first = held["order"] == "created";
            let who = held["who"].as_str().unwrap_or_default();
            if matches!(who, "assigned" | "authored") {
                search.who = who.to_owned();
            }
        }
        search
    }

    fn remember(&self, cx: &mut App) {
        let order = self.created_first.then_some("created");
        let held = json!({ "hidden": self.hidden, "order": order, "who": self.kept_who() });
        // Without the file the list only opens on everything next time.
        let _ = live::save_preferences(cx, &[(PREFERENCE, held)]);
    }

    /// Closed ones and mentions would hide new work on the next visit.
    fn kept_who(&self) -> &str {
        match self.tab() {
            Some(tab @ ("assigned" | "authored")) => tab,
            _ => "all",
        }
    }

    /// The tab in force; mentions are a filter within one.
    fn tab(&self) -> Option<&'static str> {
        let who = match self.who.as_str() {
            "mentioned" => "all",
            who => who,
        };
        let tab = TABS
            .iter()
            .find(|(_, _, status, involved)| (*status, *involved) == (&*self.status, who));
        tab.map(|(id, ..)| *id)
    }

    fn set_tab(&mut self, tab: &str) {
        let Some((_, _, status, who)) = TABS.iter().find(|(id, ..)| *id == tab) else {
            return;
        };
        self.status = (*status).to_owned();
        if *who != "all" || self.who != "mentioned" {
            self.who = (*who).to_owned();
        }
        if *who == "assigned" {
            self.assignee = None;
        }
    }

    /// Without its filters; the tab, the project, the order and what was typed have their own
    /// controls.
    fn cleared(&self) -> Self {
        let mut search = Self {
            created_first: self.created_first,
            project: self.project.clone(),
            query: self.query.clone(),
            ..Self::default()
        };
        if let Some(tab) = self.tab() {
            search.set_tab(tab);
        }
        search
    }

    fn sort(&self) -> IssueListSort {
        if self.created_first {
            IssueListSort::Created
        } else {
            IssueListSort::Updated
        }
    }

    /// What `issues.list` is asked for.
    fn payload(&self) -> Value {
        let mut payload = json!({
            "state": self.status,
            "involvement": self.who,
            "limit": PAGE,
        });
        let mut set = |key: &str, value: Option<Value>| {
            if let Some(value) = value {
                payload[key] = value;
            }
        };
        let text: String = self.query.chars().take(200).collect();
        set("projectId", self.project.clone().map(Value::from));
        set("host", self.host.clone().map(Value::from));
        set("assignee", self.assignee.clone().map(Value::from));
        set("query", (!text.is_empty()).then(|| json!(text)));
        set(
            "labels",
            (!self.labels.is_empty()).then(|| json!(self.labels)),
        );
        set(
            "excludeProjectIds",
            (!self.hidden.is_empty()).then(|| json!(self.hidden)),
        );
        set("sort", self.created_first.then(|| json!("created")));
        payload
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Row {
    Tracker {
        name: String,
        host: String,
        projects: u64,
    },
    Text(String),
    Error(String),
    Issue {
        issue: Arc<Issue>,
        show_scope: bool,
        show_tracker: bool,
        edges: Edges,
    },
    More {
        host: String,
        failed: bool,
    },
}

/// An issue that was opened beside the list.
struct Opened {
    reference: IssueRef,
    screen: Entity<IssueScreen>,
    _written: Subscription,
}

pub struct IssueList {
    theme: Theme,
    search: Search,
    input: Entity<InputState>,
    _typing: Subscription,
    connected: bool,
    can_read: bool,
    /// Whether the server has issues at all; `None` until it said so.
    supported: Option<bool>,
    projects: Option<Vec<Project>>,
    list: Loaded<Value>,
    pages: Vec<(String, HeldIssuePage)>,
    /// Answers to an older question are dropped.
    epoch: u64,
    /// The host whose next page is on its way.
    loading_more: Option<String>,
    refreshing: bool,
    counts: HashMap<&'static str, Count>,
    /// The filter came from the last visit, and gives way to everything when it holds nothing.
    remembered: bool,
    rows: TabList<Row>,
    /// The labels and people seen so far. A filter must still offer the others once it is set.
    labels: BTreeSet<String>,
    people: BTreeSet<String>,
    common_labels: HashSet<String>,
    /// The newest last.
    opened: Vec<Opened>,
    beside: Option<IssueRef>,
    /// The rows have room for no more than their title.
    tight: bool,
    debounce: Option<Task<()>>,
    poll: Option<Task<()>>,
    fixed_now: Option<i64>,
    live: Option<Subscription>,
}

impl IssueList {
    fn empty(theme: Theme, search: Search, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = input_state(window, cx, copy::SEARCH_ISSUES);
        if !search.query.is_empty() {
            input.update(cx, |input, cx| {
                input.set_value(search.query.clone(), window, cx);
            });
        }
        let typing = cx.subscribe(&input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                this.debounce = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(SEARCH_WAIT).await;
                    let _ = this.update(cx, |this, cx| this.submit_query(cx));
                }));
            }
            InputEvent::PressEnter { .. } => this.submit_query(cx),
            _ => {}
        });
        Self {
            theme,
            search,
            input,
            _typing: typing,
            connected: false,
            can_read: true,
            supported: None,
            projects: None,
            list: Loaded::default(),
            pages: Vec::new(),
            epoch: 0,
            loading_more: None,
            refreshing: false,
            counts: HashMap::new(),
            remembered: false,
            rows: TabList::default(),
            labels: BTreeSet::new(),
            people: BTreeSet::new(),
            common_labels: HashSet::new(),
            opened: Vec::new(),
            beside: None,
            tight: false,
            debounce: None,
            poll: None,
            fixed_now: None,
            live: None,
        }
    }

    /// The list on the server, which it follows.
    pub fn live(theme: Theme, search: Search, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut screen = Self::empty(theme, search, window, cx);
        screen.follow(cx);
        screen.live = Some(cx.observe_global::<Live>(|this, cx| this.follow(cx)));
        screen
    }

    /// The list `fixture.json` recorded, at the time it was recorded.
    pub fn recorded(theme: Theme, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut screen = Self::empty(theme, Search::default(), window, cx);
        screen.connected = true;
        screen.supported = Some(true);
        screen.projects = Some(vec![Project {
            id: "project-garden".to_owned(),
            title: "garden".to_owned(),
        }]);
        screen.fixed_now = ortres_shared::date_parse::date_parse("2026-03-04T12:00:00Z");
        screen.list = Loaded::known(recorded_fixture());
        screen.hold();
        screen.rebuild();
        screen
    }

    /// The list with a screen full of made-up issues of one tracker, for the pictures.
    pub fn recorded_full(theme: Theme, window: &mut Window, cx: &mut Context<Self>) -> Self {
        const TITLES: [&str; 8] = [
            "The greenhouse vents close too early on warm evenings",
            "Show how much water each bed used this week",
            "The pump starts twice when two timers end together",
            "Keep the old seed list",
            "Frost warnings arrive an hour late",
            "Let two people share one garden",
            "The moisture chart is empty after midnight",
            "Name a bed by its plants when nobody named it",
        ];
        const KINDS: [(&str, &str); 2] = [("bug", "d73a4a"), ("enhancement", "a2eeef")];
        const DIFFICULTIES: [(&str, &str); 3] = [
            ("difficulty: easy", "0e8a16"),
            ("difficulty: medium", "fbca04"),
            ("difficulty: hard", "d93f0b"),
        ];
        let mut answer = recorded_fixture();
        let label = |(name, color): (&str, &str)| json!({ "name": name, "color": color });
        let entries: Vec<_> = (0..24)
            .map(|index| {
                let mut entry = answer["entries"][index % 3].clone();
                let number = (512 - index * 3).to_string();
                entry["title"] = json!(TITLES[index % TITLES.len()]);
                entry["displayKey"] = json!(format!("#{number}"));
                entry["key"] = json!(number);
                entry["url"] = json!(format!("https://github.com/example/garden/issues/{number}"));
                entry["labels"] = json!([
                    label(("needs-triage", "fbca04")),
                    label(KINDS[index % KINDS.len()]),
                    label(DIFFICULTIES[index % DIFFICULTIES.len()]),
                ]);
                let (day, hour) = (4 - index / 12, 11 - index % 12);
                entry["updatedAt"] = json!(format!("2026-03-0{day}T{hour:02}:00:00Z"));
                entry
            })
            .collect();
        let trackers = answer["trackers"].as_array().cloned().unwrap_or_default();
        answer["entries"] = json!(entries);
        answer["trackers"] = json!(trackers.into_iter().take(1).collect::<Vec<_>>());
        let mut screen = Self::recorded(theme, window, cx);
        screen.pages.clear();
        screen.labels.clear();
        screen.list = Loaded::known(answer);
        screen.hold();
        screen.rebuild();
        screen
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let Some(live) = Live::get(cx) else {
            return;
        };
        let connected = live
            .connection()
            .is_some_and(|status| status == ortres_client::connection::ConnectionStatus::Connected);
        let supported = live.server_config().map(|config| {
            config
                .pointer("/environment/capabilities/issues")
                .and_then(Value::as_bool)
                == Some(true)
        });
        let can_read = !connected || allowed(LIST, cx);
        let projects = parts::projects(cx).or_else(|| self.projects.clone());
        let changed = connected != self.connected
            || can_read != self.can_read
            || supported != self.supported
            || projects != self.projects;
        let ready = |connected: bool, supported| connected && supported == Some(true);
        let load = ready(connected, supported) && !ready(self.connected, self.supported);
        self.connected = connected;
        self.can_read = can_read;
        self.supported = supported;
        self.projects = projects;
        if load {
            self.load(false, cx);
        }
        if changed {
            cx.notify();
        }
    }

    fn submit_query(&mut self, cx: &mut Context<Self>) {
        self.debounce = None;
        let query = self.input.read(cx).value().trim().to_owned();
        if query != self.search.query {
            self.change(cx, |search| search.query = query);
        }
    }

    fn change(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Search)) {
        self.ask(cx, true, change);
    }

    /// [`Self::change`]; `keeps` is false where the list gives way to everything by itself, which
    /// stays the last choice.
    fn ask(&mut self, cx: &mut Context<Self>, keeps: bool, change: impl FnOnce(&mut Search)) {
        let before = self.search.clone();
        change(&mut self.search);
        if self.search == before {
            return;
        }
        let kept = |it: &Search| {
            let who = it.kept_who().to_owned();
            (it.hidden.clone(), it.created_first, who)
        };
        // What the person picks ends the wait for the remembered filter.
        self.remembered = false;
        if keeps && kept(&before) != kept(&self.search) {
            self.search.remember(cx);
        }
        let without_tab = |it: &Search| {
            let mut it = it.clone();
            it.created_first = false;
            (it.status, it.who) = Default::default();
            it
        };
        if without_tab(&before) != without_tab(&self.search) {
            self.counts.clear();
        }
        let place = |it: &Search| (it.project.clone(), it.host.clone(), it.hidden.clone());
        if place(&before) != place(&self.search) {
            self.labels.clear();
            self.people.clear();
        }
        self.list.value = None;
        self.list.error = None;
        self.pages.clear();
        self.load(false, cx);
        self.rebuild();
        self.rows.state.scroll_to(ListOffset::default());
        cx.notify();
    }

    fn every_project_hidden(&self) -> bool {
        self.projects.as_ref().is_some_and(|projects| {
            !projects.is_empty()
                && projects
                    .iter()
                    .filter(|it| self.search.project.as_ref().is_none_or(|id| *id == it.id))
                    .all(|it| self.search.hidden.contains(&it.id))
        })
    }

    fn load(&mut self, refresh: bool, cx: &mut Context<Self>) {
        self.poll = None;
        if !self.connected || !self.can_read || self.every_project_hidden() {
            return;
        }
        self.epoch += 1;
        self.loading_more = None;
        self.refreshing = refresh;
        let turn = self.list.start();
        let mut payload = self.search.payload();
        if refresh {
            payload["refresh"] = json!(true);
        }
        live::call(cx, LIST, payload, move |this, result, cx| {
            let answered = result.is_ok();
            if !this.list.finish(turn, result) {
                return;
            }
            this.refreshing = false;
            if answered {
                this.hold();
            }
            this.poll_later(cx);
            this.rebuild();
            if answered && this.remembered {
                let empty = this.issues().next().is_none() && !this.has_more();
                if empty {
                    this.ask(cx, false, |search| search.set_tab("open"));
                    return;
                }
                this.remembered = false;
            }
            cx.notify();
        });
        cx.notify();
    }

    /// Takes the first page; the pages after it stay while it still says the same.
    fn hold(&mut self) {
        let Some(answer) = &self.list.value else {
            return;
        };
        let answers = [(SERVER.to_owned(), Value::clone(answer))];
        if let Some(pages) = hold_issue_pages(&answers, &self.pages) {
            self.pages = pages;
        }
    }

    fn poll_later(&mut self, cx: &mut Context<Self>) {
        let wait = self
            .list
            .value
            .as_ref()
            .and_then(|answer| answer.pointer("/poll/intervalMs")?.as_u64())
            .filter(|wait| *wait > 0)
            .unwrap_or(POLL_MS);
        self.poll = Some(cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(wait))
                .await;
            let _ = this.update(cx, |this, cx| this.load(false, cx));
        }));
    }

    /// The next page of one tracker's scopes only.
    fn load_more(&mut self, host: &str, cx: &mut Context<Self>) {
        let Some((_, page)) = self.pages.first() else {
            return;
        };
        let cursors = issue_cursors_for_host(&page.next_cursors, host);
        if cursors.is_empty() || self.loading_more.is_some() || self.list.pending {
            return;
        }
        self.loading_more = Some(host.to_owned());
        let epoch = self.epoch;
        let mut payload = self.search.payload();
        payload["cursors"] = Value::Object(cursors.clone());
        live::call(cx, LIST, payload, move |this, result, cx| {
            if epoch != this.epoch {
                return;
            }
            this.loading_more = None;
            let failure = result
                .as_ref()
                .err()
                .map(|error| readable_failure(error, copy::NEXT_PAGE_FAILED));
            if let Some((_, page)) = this.pages.first_mut() {
                let next = match (&result, &failure) {
                    (Ok(answer), _) => Ok(answer),
                    (Err(_), failure) => Err(failure.as_deref().unwrap_or_default()),
                };
                *page = continue_issue_page(page, next, Some(&cursors));
            }
            this.rebuild();
            cx.notify();
        });
        self.rebuild();
        cx.notify();
    }

    fn groups(&self) -> Vec<IssueGroup> {
        let scopes = self
            .list
            .value
            .as_ref()
            .and_then(|answer| answer.get("scopes")?.as_array().cloned())
            .unwrap_or_default();
        let mut groups = group_issues(
            &self.pages,
            &self.search.query,
            |_, project| {
                scopes
                    .iter()
                    .find(|scope| scope["projectId"] == project)
                    .map(issue_tracker_key)
            },
            self.search.sort(),
        );
        // The server names every tracker, so the menu can offer them, and reads the chosen one.
        if let Some(host) = &self.search.host {
            groups.retain(|group| {
                let named = group.tracker["host"].as_str().unwrap_or_default();
                named.eq_ignore_ascii_case(host)
            });
        }
        groups
    }

    fn rebuild(&mut self) {
        let groups = self.groups();
        let show_tracker = groups.len() > 1;
        let more_failure = self
            .pages
            .first()
            .and_then(|(_, page)| page.more_failure.clone());
        let mut rows = Vec::new();
        for group in groups {
            let text = |key: &str| group.tracker[key].as_str().unwrap_or_default().to_owned();
            let host = text("host");
            if show_tracker {
                rows.push(Row::Tracker {
                    name: tracker_name(&text("tracker")),
                    host: host.clone(),
                    projects: group.tracker["projectCount"].as_u64().unwrap_or(0),
                });
            }
            let configured = group.tracker["configured"] == true;
            if !configured {
                let detail = text("detail");
                rows.push(Row::Text(if detail.is_empty() {
                    copy::TRACKER_CANNOT_BE_READ.to_owned()
                } else {
                    detail
                }));
            }
            rows.extend(group.errors.iter().map(|error| {
                let text = |key: &str| error[key].as_str().unwrap_or_default();
                Row::Error(format!("{}: {}", text("projectTitle"), text("message")))
            }));
            let issues: Vec<Issue> = group
                .rows
                .into_iter()
                .filter_map(|row| serde_json::from_value(row).ok())
                .collect();
            if configured && issues.is_empty() && group.errors.is_empty() {
                let text = if !self.search.query.is_empty() {
                    copy::NOTHING_MATCHES
                } else if self.search.cleared() != self.search {
                    copy::NO_ISSUES_MATCH_FILTERS
                } else {
                    match self.search.tab() {
                        Some("assigned") => copy::NONE_ASSIGNED,
                        Some("authored") => copy::NONE_AUTHORED,
                        Some("closed") => copy::NO_CLOSED_ISSUES,
                        _ => copy::NO_OPEN_ISSUES,
                    }
                };
                rows.push(Row::Text(text.to_owned()));
            }
            let show_scope = issues
                .windows(2)
                .any(|pair| !pair[0].scope.eq_ignore_ascii_case(&pair[1].scope));
            let end = issues.len();
            rows.extend(
                issues
                    .into_iter()
                    .enumerate()
                    .map(|(index, issue)| Row::Issue {
                        issue: Arc::new(issue),
                        show_scope,
                        show_tracker,
                        edges: Edges {
                            first: index == 0,
                            last: index + 1 == end,
                        },
                    }),
            );
            if !group.more.is_empty() {
                rows.extend(more_failure.clone().map(Row::Error));
                rows.push(Row::More {
                    host,
                    failed: more_failure.is_some(),
                });
            }
        }
        self.rows.sync(rows);
        let common = parts::common_labels(self.issues().map(|it| it.labels.as_slice()));
        let labels: Vec<_> = self.issues().flat_map(|it| &it.labels).cloned().collect();
        let people: Vec<_> = self
            .issues()
            .flat_map(|it| &it.assignees)
            .map(|it| it.login.clone())
            .collect();
        self.common_labels = common;
        self.labels.extend(labels.into_iter().map(|it| it.name));
        self.people.extend(people);
        self.count();
    }

    fn has_more(&self) -> bool {
        (self.pages.first()).is_some_and(|(_, page)| !page.next_cursors.is_empty())
    }

    /// The numbers that the rows tell, without asking a tracker for them.
    fn count(&mut self) {
        let Some(tab) = self.search.tab() else {
            return;
        };
        let Some(answer) = self.list.value.clone() else {
            return;
        };
        let more = self.has_more();
        let all = tab == "open" && self.search.who == "all" && !more;
        let shown = self.issues().count();
        self.counts.insert(tab, (shown, more));
        let login = |issue: &Issue| {
            let login = answer["viewers"][issue.host.as_str()].as_str()?.trim();
            (!login.is_empty()).then(|| login.to_lowercase())
        };
        if !all || self.issues().any(|issue| login(issue).is_none()) {
            return;
        }
        let is_me = |issue: &Issue, actor: &str| login(issue) == Some(actor.trim().to_lowercase());
        let authored = self
            .issues()
            .filter(|it| it.author.as_ref().is_some_and(|by| is_me(it, &by.login)))
            .count();
        let assigned = self
            .issues()
            .filter(|it| it.assignees.iter().any(|by| is_me(it, &by.login)))
            .count();
        self.counts.insert("authored", (authored, false));
        self.counts.insert("assigned", (assigned, false));
    }

    fn tabs(&self, cx: &mut Context<Self>) -> AnyElement {
        let tabs = TABS
            .iter()
            .map(|(id, label, _, who)| {
                let count = self.counts.get(id).copied().filter(|_| *who != "all");
                ViewTab {
                    id: *id,
                    label: *label,
                    after: parts::tab_count(&self.theme, count),
                }
            })
            .collect();
        let pick = Self::pick(cx, |search, tab| search.set_tab(tab));
        parts::view_tabs(
            &self.theme,
            "list-tabs",
            copy::LIST_TABS,
            tabs,
            self.search.tab(),
            pick,
        )
        .border_b_1()
        .border_color(self.theme.colors.border)
        .into_any_element()
    }

    fn pick(cx: &Context<Self>, set: impl Fn(&mut Search, &str) + 'static) -> Pick {
        let screen = cx.entity().downgrade();
        Rc::new(move |value, _, cx| {
            let _ = screen.update(cx, |this, cx| this.change(cx, |search| set(search, value)));
        })
    }

    /// The trackers the server named, as `(host, name)`.
    fn trackers(&self) -> Vec<(String, String)> {
        let trackers = self
            .list
            .value
            .as_ref()
            .and_then(|answer| answer.get("trackers")?.as_array().cloned())
            .unwrap_or_default();
        trackers
            .iter()
            .filter_map(|it| {
                let host = it["host"].as_str()?.to_owned();
                let name = tracker_name(it["tracker"].as_str()?);
                let label = if name.eq_ignore_ascii_case(&host) {
                    name
                } else {
                    format!("{name} · {host}")
                };
                Some((host, label))
            })
            .collect()
    }

    fn issues(&self) -> impl Iterator<Item = &Issue> {
        self.rows.rows.iter().filter_map(|row| match row {
            Row::Issue { issue, .. } => Some(issue.as_ref()),
            _ => None,
        })
    }

    fn filters(&self, cx: &Context<Self>) -> Vec<Filter> {
        let search = &self.search;
        let mut filters = Vec::new();
        let sorted = |names: &BTreeSet<String>| {
            let mut names: Vec<_> = names.iter().cloned().collect();
            names.sort_by_key(|name| name.to_lowercase());
            names
        };
        let mut people = parts::named_choices(
            copy::ANYONE,
            sorted(&self.people),
            search.assignee.as_slice(),
            AssetIcon::UserRound,
        );
        people.insert(1, Choice::new(ME, copy::ME, AssetIcon::UserRound));
        let who = if search.who == "assigned" {
            ME.to_owned()
        } else {
            search.assignee.clone().unwrap_or_default()
        };
        filters.push(Filter {
            label: copy::ASSIGNED_TO_FILTER.into(),
            choices: people,
            values: vec![who],
            pick: Self::pick(cx, |search, value| {
                if value == ME {
                    search.set_tab("assigned");
                } else {
                    if search.who == "assigned" {
                        search.who = "all".to_owned();
                    }
                    search.assignee = chosen(value);
                }
            }),
        });
        let mut groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut single = Vec::new();
        for label in sorted(&self.labels) {
            match parts::grouped_label(&label) {
                Some((group, _)) => groups.entry(group.to_owned()).or_default().push(label),
                None => single.push(label),
            }
        }
        // A group of one is no choice.
        groups.retain(|_, labels| {
            let several = labels.len() > 1;
            if !several {
                single.append(labels);
            }
            several
        });
        single.sort_by_key(|label| label.to_lowercase());
        let in_group = |label: &String| {
            parts::grouped_label(label).is_some_and(|(group, _)| groups.contains_key(group))
        };
        let (grouped, plain): (Vec<_>, Vec<_>) = search.labels.iter().cloned().partition(in_group);
        let held = grouped.clone();
        filters.push(Filter {
            label: copy::LABELS.into(),
            choices: parts::named_choices(copy::ANY, single, &plain, AssetIcon::Tag),
            values: if plain.is_empty() {
                vec![String::new()]
            } else {
                plain
            },
            pick: Self::pick(cx, move |search, value| {
                if value.is_empty() {
                    search.labels.clone_from(&held);
                } else {
                    parts::toggle(&mut search.labels, value);
                }
            }),
        });
        for (group, labels) in &groups {
            let of_group = |label: &String| {
                parts::grouped_label(label).is_some_and(|(it, _)| it == group.as_str())
            };
            let mut choices = vec![Choice::new("", copy::ANY, AssetIcon::Layers)];
            choices.extend(labels.iter().map(|label| {
                let name = parts::grouped_label(label).map_or(label.as_str(), |(_, name)| name);
                Choice::new(label, name, AssetIcon::Tag)
            }));
            let value = grouped.iter().find(|label| of_group(label));
            let group = group.clone();
            filters.push(Filter {
                label: parts::capitalized(&group).into(),
                choices,
                values: vec![value.cloned().unwrap_or_default()],
                // A tracker looks for every label at once, and an issue has one of a group.
                pick: Self::pick(cx, move |search, value| {
                    search.labels.retain(|label| {
                        parts::grouped_label(label).is_none_or(|(it, _)| it != group)
                    });
                    search.labels.extend(chosen(value));
                }),
            });
        }
        let mentioned = search.who == "mentioned";
        filters.push(Filter {
            label: copy::MENTIONS.into(),
            choices: vec![
                Choice::new("", copy::ANYONE, AssetIcon::Users),
                Choice::new("mentioned", copy::MENTIONING_ME, AssetIcon::AtSign),
            ],
            values: vec![if mentioned { "mentioned" } else { "" }.to_owned()],
            // A tracker answers for one involvement at a time.
            pick: Self::pick(cx, |search, value| {
                search.who = if value.is_empty() { "all" } else { value }.to_owned();
            }),
        });
        let trackers = self.trackers();
        if trackers.len() > 1 || search.host.is_some() {
            let mut choices = vec![Choice::new("", copy::SHOW_ALL, AssetIcon::Layers)];
            choices.extend(
                trackers
                    .into_iter()
                    .map(|(host, label)| Choice::new(host, label, AssetIcon::Ticket)),
            );
            filters.push(Filter {
                label: copy::TRACKER.into(),
                choices,
                values: vec![search.host.clone().unwrap_or_default()],
                pick: Self::pick(cx, |search, value| search.host = chosen(value)),
            });
        }
        if let Some(projects) = self.projects.as_ref().filter(|it| !it.is_empty()) {
            let mut choices = vec![Choice::new("", copy::SHOW_ALL, AssetIcon::Layers)];
            choices.extend(
                projects
                    .iter()
                    .map(|it| Choice::new(&it.id, &it.title, AssetIcon::Folder)),
            );
            let shown = projects
                .iter()
                .map(|it| it.id.clone())
                .filter(|id| !search.hidden.contains(id))
                .collect();
            filters.push(Filter {
                label: copy::PROJECTS.into(),
                choices,
                values: shown,
                pick: Self::pick(cx, |search, value| parts::toggle(&mut search.hidden, value)),
            });
        }
        filters
    }

    /// Every filter in force, and what the list shows when that is no tab.
    fn chips(&self, cx: &Context<Self>) -> Vec<Chip> {
        let search = &self.search;
        let mut chips = Vec::new();
        let mut add = |key: &str, label: String, off: Box<dyn Fn(&mut Search)>| {
            let remove = Self::pick(cx, move |search, _| off(search));
            chips.push(Chip {
                key: key.to_owned(),
                label,
                remove: Rc::new(move |window, cx| remove("", window, cx)),
            });
        };
        if search.tab().is_none() {
            let state = match search.status.as_str() {
                "all" => Some(copy::OPEN_AND_CLOSED),
                "closed" => Some(copy::CLOSED),
                _ => None,
            };
            if let Some(label) = state {
                let off = |it: &mut Search| it.status = Search::default().status;
                add("state", label.to_owned(), Box::new(off));
            }
            let who = match search.who.as_str() {
                "assigned" => Some(copy::ASSIGNED_TO_ME),
                "authored" => Some(copy::OPENED_BY_ME),
                _ => None,
            };
            if let Some(label) = who {
                let off = |it: &mut Search| it.who = Search::default().who;
                add("who", label.to_owned(), Box::new(off));
            }
        }
        if search.who == "mentioned" {
            let off = |it: &mut Search| it.who = Search::default().who;
            add("mentioned", copy::MENTIONING_ME.to_owned(), Box::new(off));
        }
        if let Some(who) = &search.assignee {
            let label = format!("{}: {who}", copy::ASSIGNED_TO_FILTER);
            add("assignee", label, Box::new(|it| it.assignee = None));
        }
        for label in &search.labels {
            let name = format!("{}: {label}", copy::LABELS);
            let held = label.clone();
            let off = move |it: &mut Search| it.labels.retain(|label| *label != held);
            add(&format!("label-{label}"), name, Box::new(off));
        }
        if let Some(host) = &search.host {
            let named = self.trackers().into_iter().find(|(it, _)| it == host);
            let named = named.map_or_else(|| host.clone(), |(_, label)| label);
            let label = format!("{}: {named}", copy::TRACKER);
            add("host", label, Box::new(|it| it.host = None));
        }
        if !search.hidden.is_empty() {
            let label = copy::projects_hidden(search.hidden.len());
            add("projects", label, Box::new(|it| it.hidden.clear()));
        }
        chips
    }

    fn toolbar(&self, filters: usize, cx: &mut Context<Self>) -> Div {
        let theme = &self.theme;
        let mut buttons = Vec::new();
        if let Some(projects) = self.projects.as_ref().filter(|it| !it.is_empty()) {
            buttons.push(parts::project_button(
                theme,
                projects,
                self.search.project.as_deref(),
                Self::pick(cx, |search, value| search.project = chosen(value)),
            ));
        }
        let order = if self.search.created_first {
            "created"
        } else {
            "updated"
        };
        buttons.push(parts::choice_button(
            theme,
            "list-sort",
            AssetIcon::ArrowDownUp,
            copy::SORT_ISSUES,
            vec![
                Choice::new("updated", copy::RECENTLY_UPDATED, AssetIcon::Clock),
                Choice::new("created", copy::NEWEST, AssetIcon::CalendarArrowDown),
            ],
            order.to_owned(),
            Self::pick(cx, |search, value| {
                search.created_first = value == "created"
            }),
        ));
        buttons.push(parts::filter_button(theme, self.filters(cx), filters, None));
        buttons.push(
            IconButton::new("list-refresh", Icon::new(AssetIcon::RefreshCw))
                .label(copy::REFRESH_ISSUES)
                .variant(ButtonVariant::Outline)
                .loading(self.refreshing)
                .disabled(!self.connected || self.list.pending)
                .on_click(cx.listener(|this, _, _, cx| this.load(true, cx)))
                .into_any_element(),
        );
        let field = div()
            .on_action(cx.listener(|this, _: &Escape, window, cx| {
                this.input
                    .update(cx, |input, cx| input.set_value("", window, cx));
                this.submit_query(cx);
            }))
            .child(
                InputField::new("list-search", self.input.clone())
                    .size(InputSize::Compact)
                    .icon(AssetIcon::Search)
                    .aria_label(copy::SEARCH_ISSUES),
            );
        parts::toolbar(field, buttons)
    }

    /// Opens an issue beside the list. One that was open before has what was typed in it.
    fn open_beside(&mut self, reference: IssueRef, window: &mut Window, cx: &mut Context<Self>) {
        let held = self.opened.iter().position(|it| it.reference == reference);
        let opened = match held {
            Some(index) => {
                let opened = self.opened.remove(index);
                opened.screen.update(cx, |screen, cx| screen.refresh(cx));
                opened
            }
            None => {
                let (theme, named) = (self.theme.clone(), Some(reference.clone()));
                let list = cx.entity().downgrade();
                let close: Close = Rc::new(move |_, cx| {
                    let _ = list.update(cx, |this, cx| {
                        this.beside = None;
                        cx.notify();
                    });
                });
                let screen = cx.new(|cx| IssueScreen::live(theme, named, window, cx).closes(close));
                let written = cx.subscribe(&screen, |this, _, _: &Written, cx| {
                    this.load(true, cx);
                });
                Opened {
                    reference: reference.clone(),
                    screen,
                    _written: written,
                }
            }
        };
        self.opened.push(opened);
        if self.opened.len() > OPENED {
            self.opened.remove(0);
        }
        self.beside = Some(reference);
        cx.notify();
    }

    /// The list with the recorded issue beside it, for the pictures.
    pub fn with_recorded_issue(mut self, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let Some(reference) = self.issues().next().map(Issue::reference) else {
            return self;
        };
        let theme = self.theme.clone();
        let close: Close = Rc::new(|_, _| {});
        let screen = cx.new(|cx| IssueScreen::recorded(theme, window, cx).closes(close));
        let written = cx.subscribe(&screen, |_, _, _: &Written, _| {});
        self.opened.push(Opened {
            reference: reference.clone(),
            screen,
            _written: written,
        });
        self.beside = Some(reference);
        self
    }

    fn body(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.connected && !self.rows.rows.is_empty() && !self.every_project_hidden() {
            return list(
                self.rows.state.clone(),
                cx.processor(|this: &mut Self, index: usize, _, cx| this.row(index, cx)),
            )
            .size_full()
            .into_any_element();
        }
        parts::column(self.empty_body(cx)).into_any_element()
    }

    fn empty_body(&self, cx: &mut Context<Self>) -> AnyElement {
        let empty = |id: &'static str, title: &'static str| {
            Empty::new(id)
                .icon(AssetIcon::CircleDot, EmptyMediaVariant::Icon)
                .title(title)
        };
        if !self.connected {
            return empty("list-offline", copy::NOT_CONNECTED).into_any_element();
        }
        if self.supported == Some(false) {
            return empty("list-unsupported", copy::ISSUES_UNAVAILABLE)
                .description(copy::ISSUES_UNAVAILABLE_DETAIL)
                .into_any_element();
        }
        if !self.can_read {
            return empty("list-refused", copy::NO_PERMISSION).into_any_element();
        }
        if self.every_project_hidden() {
            return empty("list-all-hidden", copy::EVERY_PROJECT_HIDDEN)
                .action(
                    Button::new("list-show-projects")
                        .label(copy::SHOW_ALL_PROJECTS)
                        .variant(ButtonVariant::Outline)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.change(cx, |search| search.hidden.clear());
                        })),
                )
                .into_any_element();
        }
        if self.list.value.is_some() {
            return empty("list-no-trackers", copy::NO_TRACKERS)
                .description(copy::NO_TRACKERS_DETAIL)
                .into_any_element();
        }
        if let Some(error) = &self.list.error
            && !self.list.pending
        {
            return Failed::new("list-failed", copy::ISSUES_UNAVAILABLE)
                .description(readable_failure(error, copy::ERROR))
                .retry_label(copy::RETRY)
                .on_retry(cx.listener(|this, _, _, cx| this.load(false, cx)))
                .into_any_element();
        }
        parts::ghost(&self.theme, 7, None)
    }

    fn row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.rows.rows.get(index) else {
            return gpui_kit::Empty.into_any_element();
        };
        let muted = self.theme.colors.muted_foreground;
        let content = match row {
            Row::Tracker {
                name,
                host,
                projects,
            } => {
                let more = if name.eq_ignore_ascii_case(host) {
                    format!("· {}", copy::projects(*projects))
                } else {
                    format!("· {host} · {}", copy::projects(*projects))
                };
                div()
                    .pt(px(if index == 0 { 0. } else { 24. }))
                    .px_3()
                    .pb_1()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_xs()
                    .text_color(muted)
                    .child(icon(AssetIcon::Ticket, 14., muted))
                    .child(div().font_weight(FontWeight::MEDIUM).child(name.clone()))
                    .child(more)
                    .into_any_element()
            }
            Row::Text(text) => div()
                .px_3()
                .text_sm()
                .text_color(muted)
                .child(text.clone())
                .into_any_element(),
            Row::Error(text) => div()
                .px_3()
                .text_xs()
                .text_color(self.theme.colors.destructive_foreground)
                .child(text.clone())
                .into_any_element(),
            Row::Issue {
                issue,
                show_scope,
                show_tracker,
                edges,
            } => self.issue(
                issue,
                (*show_scope, *show_tracker),
                *edges,
                cx.entity().downgrade(),
            ),
            Row::More { host, failed } => {
                let loading = self.loading_more.as_ref() == Some(host);
                let label = match (loading, failed) {
                    (true, _) => copy::LOADING,
                    (false, true) => copy::RETRY,
                    (false, false) => copy::LOAD_MORE,
                };
                let next = host.clone();
                div()
                    .flex()
                    .child(
                        Button::new(format!("list-more-{host}"))
                            .label(label)
                            .size(ButtonSize::Sm)
                            .variant(ButtonVariant::GhostMuted)
                            .disabled(self.loading_more.is_some())
                            .on_click(cx.listener(move |this, _, _, cx| this.load_more(&next, cx))),
                    )
                    .into_any_element()
            }
        };
        parts::column(content).into_any_element()
    }

    fn issue(
        &self,
        issue: &Issue,
        (show_scope, show_tracker): (bool, bool),
        edges: Edges,
        screen: WeakEntity<Self>,
    ) -> AnyElement {
        let theme = &self.theme;
        let id = format!("{}-{}-{}", issue.host, issue.scope, issue.key);
        let (glyph, color) = issue.state.look(theme);
        let glyph = hinted(
            format!("row-state-{id}"),
            issue.state.name.clone(),
            icon(glyph, 16., color),
        );
        let mut facts = vec![issue.display_key.clone()];
        facts.extend(issue.author.as_ref().map(|it| it.login.clone()));
        let now = self.fixed_now.unwrap_or_else(now_ms);
        facts.push(relative_time(&issue.updated_at, now));
        facts.extend(show_tracker.then(|| tracker_name(&issue.tracker)));
        facts.extend(show_scope.then(|| issue.scope.clone()));
        let room = if self.tight { 1 } else { 3 };
        let labels = parts::row_labels(theme, &id, &issue.labels, &self.common_labels, room);
        let mut meta: Vec<_> = labels.into_iter().collect();
        // Every row of "Assigned to me" would show the same person.
        if !self.tight && self.search.who != "assigned" {
            meta.extend(parts::row_assignees(theme, &id, &issue.assignees));
        }
        let comments = (issue.comment_count > 0).then(|| {
            div()
                .flex()
                .items_center()
                .gap(px(2.))
                .text_color(theme.colors.muted_foreground)
                .child(icon(
                    AssetIcon::MessageSquare,
                    12.,
                    theme.colors.muted_foreground,
                ))
                .child(issue.comment_count.to_string())
                .into_any_element()
        });
        let lines = RowLines {
            title: issue.title.clone(),
            facts,
            meta,
            side: comments.into_iter().collect(),
            open: self.beside.as_ref() == Some(&issue.reference()),
        };
        let reference = issue.reference();
        parts::list_row(
            theme,
            format!("row-{id}"),
            format!("{} {}", issue.display_key, issue.title),
            glyph.into_any_element(),
            lines,
            edges,
            move |_, window, cx| {
                let reference = reference.clone();
                let _ = screen.update(cx, |this, cx| this.open_beside(reference, window, cx));
            },
        )
    }
}

impl Render for IssueList {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.theme = Theme::installed(cx).tracker();
        self.tight = parts::is_tight(window, self.beside.is_some());
        let screen = cx.entity().downgrade();
        let chips = self.chips(cx);
        let filters = chips.len();
        let chips = parts::filter_chips(&self.theme, chips, move |_, _, cx| {
            let _ = screen.update(cx, |this, cx| {
                this.change(cx, |search| *search = search.cleared());
            });
        });
        let stale = self
            .list
            .error
            .as_ref()
            .filter(|_| self.list.value.is_some());
        let alert = stale.map(|error| {
            let error = readable_failure(error, copy::ERROR);
            Alert::new("list-error")
                .variant(AlertVariant::Warning)
                .description(copy::SHOWING_LOADED.replace("{error}", &error))
                .action(
                    Button::new("list-retry")
                        .label(copy::RETRY)
                        .size(ButtonSize::Xs)
                        .variant(ButtonVariant::Outline)
                        .loading(self.list.pending)
                        .on_click(cx.listener(|this, _, _, cx| this.load(false, cx))),
                )
        });
        let head = div()
            .flex()
            .flex_col()
            .gap_3()
            .pt_4()
            .pb(px(14.))
            .child(self.toolbar(filters, cx))
            .child(self.tabs(cx))
            .children(chips)
            .children(alert);
        let list = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(parts::header(
                &self.theme,
                parts::ISSUES,
                self.search.project.as_deref(),
            ))
            .child(parts::column(head))
            .child(div().flex_1().min_h_0().child(self.body(cx)));
        let panel = self.beside.as_ref().and_then(|reference| {
            let opened = self.opened.iter().find(|it| it.reference == *reference)?;
            let page = opened.screen.clone();
            Some(parts::beside(&self.theme, window, page))
        });
        parts::page(&self.theme).child(
            div()
                .relative()
                .flex()
                .size_full()
                .min_h_0()
                .child(list)
                .children(panel),
        )
    }
}

fn chosen(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_owned())
}

fn recorded_fixture() -> Value {
    serde_json::from_str(include_str!("fixture.json")).unwrap_or(Value::Null)
}
