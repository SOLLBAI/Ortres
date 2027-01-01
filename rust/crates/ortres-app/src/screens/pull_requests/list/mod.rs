//! The pull requests of every project (`apps/web/src/components/pullRequest/PullRequestsPage.tsx`).

pub mod model;
pub(in crate::screens) mod parts;
pub mod strings;
#[cfg(test)]
mod tests;
mod views;

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::Icon;
use gpui_kit::component::input::{Escape, InputEvent, InputState};
use gpui_kit::*;
use serde_json::{Value, json};

use self::views::Views;
use super::code;
use super::detail::model::{
    ChecksState, Reference, Target, host_label, readable_failure, relative_time,
};
use super::detail::parts::{checks_look, diff_stat, hinted, icon, outcome_look, state_look};
use super::detail::{Loaded, PullRequestScreen, allowed, decode, now_ms};
use super::timeline::TabList;
use super::timeline::model::Outcome;
use crate::live::{self, Live};
use crate::screens::add_project::{self, Start};
use crate::shell::route::Route;
use crate::shell::{Kept, Shell};
use crate::theme::Theme;
use crate::ui::input::input_state;
use crate::ui::{
    Alert, AlertVariant, Button, ButtonSize, ButtonVariant, Empty, EmptyMediaVariant, Failed,
    IconButton, InputField, InputSize,
};
use model::{Answer, Count, Entry, MAX_PAGE, PAGE, Quick, Role as GroupRole, Search, Sort};
use parts::{Chip, Choice, Filter, Pick, Project, RowLines};
use strings as copy;

pub const SCREEN_ID: &str = "P3";
pub const IMPLEMENTED: bool = true;

const LIST: &str = "pullRequests.list";
const STATS: &str = "pullRequests.listStats";
/// The most pull requests one `listStats` takes.
const STATS_LIMIT: usize = 500;
/// The project, the order and the quick filter, which come back on the next visit. A filter of the
/// menu does not: it would hide new work without saying so (`pullRequestListPreferences.ts`).
const PREFERENCE: &str = "t3.pullRequests.preferences";

impl Search {
    /// The route's search, or what is remembered when the route names nothing.
    fn opening(route: &Route, cx: &App) -> Self {
        let mut search = Self::from_route(route);
        if !route.search().is_empty() {
            return search;
        }
        let held = Live::get(cx).and_then(|live| live.preferences().values().get(PREFERENCE));
        if let Some(held) = held {
            let known = parts::projects(cx);
            let project = held["projectId"].as_str().map(str::to_owned);
            // A project that is gone would leave the list empty.
            search.project = project.filter(|id| {
                known
                    .as_ref()
                    .is_none_or(|known| known.iter().any(|it| it.id == *id))
            });
            search.sort = Sort::parse(held["sort"].as_str().unwrap_or_default());
            if let Some(quick) = held["quick"].as_str().and_then(Quick::parse) {
                quick.apply(&mut search);
            }
        }
        search
    }

    fn remember(&self, cx: &mut App) {
        let quick = Quick::of(self).unwrap_or(Quick::All).name();
        let held = json!({ "projectId": self.project, "sort": self.sort.name(), "quick": quick });
        // Without the file the list only opens on everything next time.
        let _ = live::save_preferences(cx, &[(PREFERENCE, held)]);
    }
}

const SEARCH_WAIT: Duration = Duration::from_millis(300);
const POLL_MS: u64 = 45_000;

pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    let theme = shell.theme().clone();
    let search = Search::opening(shell.route(), cx);
    let key = format!("{SCREEN_ID}:{}", shell.route().search());
    let remembered = shell.route().search().is_empty() && Quick::of(&search) != Some(Quick::All);
    shell.kept_view(key, window, cx, |window, cx| {
        let mut list = PullRequestList::live(theme, search, window, cx);
        list.remembered = remembered;
        list
    })
}

#[derive(Clone, Debug, PartialEq)]
enum Row {
    Heading(GroupRole, usize),
    Entry(Arc<Entry>),
    LoadMore,
    Note(bool, &'static str),
}

pub struct PullRequestList {
    theme: Theme,
    search: Search,
    input: Entity<InputState>,
    _typing: Subscription,
    connected: bool,
    can_read: bool,
    projects: Option<Vec<Project>>,
    list: Loaded<Answer>,
    /// How many rows a refresh asks for: the ones already shown.
    limit: usize,
    /// Answers to an older question are dropped.
    epoch: u64,
    authored: Vec<Entry>,
    reviewing: Vec<Entry>,
    counts: HashMap<Quick, Count>,
    /// The filter came from the last visit, and gives way to everything when it holds nothing.
    remembered: bool,
    /// How many comments of each pull request are kept on this computer only.
    unsent: HashMap<String, usize>,
    /// Pull requests whose line counts were asked for.
    measured: HashSet<String>,
    /// What the footer says while more rows are on their way.
    loading_more: Option<&'static str>,
    refreshing: bool,
    rows: TabList<Row>,
    debounce: Option<Task<()>>,
    poll: Option<Task<()>>,
    views: Views,
    /// The pull request open beside the list, and whether the panel shows it.
    detail: Option<Entity<PullRequestScreen>>,
    detail_shown: bool,
    detail_changes: Option<Subscription>,
    /// The page was left and is only kept, so it does not ask on a timer.
    away: bool,
    fixed_now: Option<i64>,
    live: Option<Subscription>,
}

impl PullRequestList {
    fn empty(theme: Theme, search: Search, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = input_state(window, cx, copy::SEARCH_PLACEHOLDER);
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
            projects: None,
            list: Loaded::default(),
            limit: PAGE,
            epoch: 0,
            authored: Vec::new(),
            reviewing: Vec::new(),
            counts: HashMap::new(),
            remembered: false,
            unsent: HashMap::new(),
            measured: HashSet::new(),
            loading_more: None,
            refreshing: false,
            rows: TabList::default(),
            debounce: None,
            poll: None,
            views: Views::default(),
            detail: None,
            detail_shown: false,
            detail_changes: None,
            away: false,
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
        let recorded = recorded_fixture();
        screen.connected = true;
        screen.projects = Some(vec![Project {
            id: "project-garden".to_owned(),
            title: "garden".to_owned(),
        }]);
        screen.fixed_now = ortres_shared::date_parse::date_parse("2026-03-04T12:00:00Z");
        if let Ok(answer) = decode::<Answer>(LIST, recorded) {
            screen.list = Loaded::known(answer);
        }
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
        let can_read = !connected || allowed(LIST, cx);
        let projects = parts::projects(cx).or_else(|| self.projects.clone());
        let changed =
            connected != self.connected || can_read != self.can_read || projects != self.projects;
        let reconnected = connected && !self.connected;
        self.connected = connected;
        self.can_read = can_read;
        self.projects = projects;
        if reconnected {
            self.load(cx);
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

    fn clear_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.submit_query(cx);
    }

    /// Asks another question; the rows of the last one do not answer it.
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
        let kept = |it: &Search| (it.project.clone(), it.sort, Quick::of(it));
        // What the person picks ends the wait for the remembered filter.
        self.remembered = false;
        if keeps && kept(&before) != kept(&self.search) {
            self.search.remember(cx);
        }
        let without_quick = |it: &Search| {
            let mut it = it.clone();
            it.sort = Sort::default();
            Quick::All.apply(&mut it);
            it
        };
        if without_quick(&before) != without_quick(&self.search) {
            self.counts.clear();
        }
        let sort_only = Search {
            sort: before.sort,
            ..self.search.clone()
        } == before;
        if !sort_only {
            self.list.value = None;
            self.list.error = None;
            self.limit = PAGE;
            self.authored.clear();
            self.reviewing.clear();
            self.load(cx);
        }
        self.rebuild();
        self.rows.state.scroll_to(ListOffset::default());
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.poll = None;
        if !self.connected || !self.can_read {
            return;
        }
        self.epoch += 1;
        self.loading_more = None;
        let turn = self.list.start();
        let payload = self
            .search
            .payload(&self.search.involvement, self.limit, None);
        live::call(cx, LIST, payload, move |this, result, cx| {
            let result = result.and_then(|value| decode::<Answer>(LIST, value));
            let answered = result.is_ok();
            if this.list.finish(turn, result) {
                this.refreshing = false;
                this.loading_more = None;
                if answered && this.remembered {
                    let empty = (this.list.value.as_ref())
                        .is_some_and(|it| it.entries.is_empty() && !it.has_more());
                    if empty {
                        this.ask(cx, false, |search| Quick::All.apply(search));
                        return;
                    }
                    this.remembered = false;
                }
                if answered {
                    this.load_partitions(cx);
                }
                this.arrived(cx);
            }
        });
        cx.notify();
    }

    /// The viewer's own and requested pull requests, which the first page may not hold.
    fn load_partitions(&mut self, cx: &mut Context<Self>) {
        let holds_rows = self
            .list
            .value
            .as_ref()
            .is_some_and(|answer| !answer.entries.is_empty());
        if !holds_rows || !self.search.wants_partitions() {
            self.authored.clear();
            self.reviewing.clear();
            return;
        }
        let epoch = self.epoch;
        for involvement in ["authored", "reviewing"] {
            let payload = self.search.payload(involvement, PAGE, None);
            live::call(cx, LIST, payload, move |this, result, cx| {
                let Ok(answer) = result.and_then(|value| decode::<Answer>(LIST, value)) else {
                    return;
                };
                if epoch != this.epoch {
                    return;
                }
                match involvement {
                    "authored" => this.authored = answer.entries,
                    _ => {
                        let count = model::reviewing_count(&answer);
                        this.counts.insert(Quick::NeedsMyReview, count);
                        this.reviewing = answer.entries;
                    }
                }
                this.arrived(cx);
            });
        }
    }

    fn load_more(&mut self, cx: &mut Context<Self>) {
        let Some(answer) = &self.list.value else {
            return;
        };
        if self.loading_more.is_some() || self.list.pending {
            return;
        }
        if answer.next_cursors.is_empty() {
            self.limit = (self.limit + PAGE).min(MAX_PAGE);
            self.load(cx);
            self.loading_more = Some(copy::UPDATING_PULL_REQUESTS);
            self.rebuild();
            cx.notify();
            return;
        }
        self.loading_more = Some(copy::LOADING_MORE);
        let epoch = self.epoch;
        let payload =
            self.search
                .payload(&self.search.involvement, PAGE, Some(&answer.next_cursors));
        live::call(cx, LIST, payload, move |this, result, cx| {
            if epoch != this.epoch {
                return;
            }
            this.loading_more = None;
            match result.and_then(|value| decode::<Answer>(LIST, value)) {
                Ok(page) => {
                    if let Some(held) = &mut this.list.value {
                        let held = Arc::make_mut(held);
                        held.append(page);
                        this.limit = this.limit.max(held.entries.len()).min(MAX_PAGE);
                    }
                    this.list.error = None;
                }
                Err(error) => this.list.error = Some(error),
            }
            this.arrived(cx);
        });
        self.rebuild();
        cx.notify();
    }

    /// Has the server ask the hosts again, not its own memory of them.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.refreshing || !self.connected {
            return;
        }
        self.refreshing = true;
        live::call(cx, "pullRequests.invalidate", json!({}), |this, _, cx| {
            this.load(cx)
        });
        cx.notify();
    }

    fn arrived(&mut self, cx: &mut Context<Self>) {
        if let Some(answer) = &self.list.value {
            self.counts
                .extend(model::quick_counts(&self.search, answer));
        }
        self.unsent = code::unsent(cx);
        self.load_stats(cx);
        let wait = self
            .list
            .value
            .as_ref()
            .and_then(|answer| answer.poll.as_ref()?.interval_ms)
            .unwrap_or(POLL_MS);
        self.poll = (!self.away).then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(wait))
                    .await;
                let _ = this.update(cx, |this, cx| this.load(cx));
            })
        });
        self.rebuild();
        cx.notify();
    }

    /// Lists come without line counts from hosts that count them one pull request at a time.
    fn load_stats(&mut self, cx: &mut Context<Self>) {
        let held = self.list.value.iter().flat_map(|answer| &answer.entries);
        let refs: Vec<_> = held
            .chain(&self.authored)
            .chain(&self.reviewing)
            .filter(|entry| entry.additions + entry.deletions == 0)
            .filter(|entry| self.measured.insert(entry.url.clone()))
            .take(STATS_LIMIT)
            .map(|entry| reference(entry).payload())
            .collect();
        if refs.is_empty() {
            return;
        }
        live::call(cx, STATS, json!({ "refs": refs }), |this, result, cx| {
            let Ok(answer) = result else {
                return;
            };
            this.measure(&answer);
            this.rebuild();
            cx.notify();
        });
    }

    fn measure(&mut self, answer: &Value) {
        let Some(stats) = answer["stats"].as_array() else {
            return;
        };
        let measure = |entry: &mut Entry| {
            let stat = stats.iter().find(|stat| {
                stat["number"] == entry.number
                    && stat["projectId"] == entry.project_id.as_str()
                    && stat["repository"] == entry.repository.as_str()
            });
            if let Some(stat) = stat {
                entry.additions = stat["additions"].as_u64().unwrap_or(0);
                entry.deletions = stat["deletions"].as_u64().unwrap_or(0);
            }
        };
        if let Some(held) = &mut self.list.value {
            Arc::make_mut(held).entries.iter_mut().for_each(measure);
        }
        self.authored.iter_mut().for_each(measure);
        self.reviewing.iter_mut().for_each(measure);
    }

    fn rebuild(&mut self) {
        let Some(answer) = &self.list.value else {
            self.rows.sync(Vec::new());
            return;
        };
        let text = self.search.text();
        let mut groups = if self.search.involvement == "all" {
            model::group(answer, &self.authored, &self.reviewing)
        } else {
            vec![model::Group {
                role: GroupRole::Others,
                entries: answer.entries.clone(),
            }]
        };
        for group in &mut groups {
            model::rank(&mut group.entries, &text);
        }
        model::sort_groups(&mut groups, &self.search);
        let mut rows = Vec::new();
        for group in groups {
            if self.search.involvement == "all" {
                rows.push(Row::Heading(group.role, group.entries.len()));
            }
            rows.extend(group.entries.into_iter().map(|it| Row::Entry(Arc::new(it))));
        }
        if !rows.is_empty() {
            rows.extend(self.footer(answer));
        }
        self.rows.sync(rows);
    }

    fn footer(&self, answer: &Answer) -> Option<Row> {
        let more = answer.has_more();
        if let Some(text) = self.loading_more {
            Some(Row::Note(true, text))
        } else if more && answer.next_cursors.is_empty() && self.limit >= MAX_PAGE {
            Some(Row::Note(false, copy::NARROW_SEARCH))
        } else if more {
            Some(Row::LoadMore)
        } else {
            (answer.entries.len() >= PAGE).then_some(Row::Note(false, copy::ALL_LOADED))
        }
    }

    fn pick(cx: &Context<Self>, set: impl Fn(&mut Search, &str) + 'static) -> Pick {
        let screen = cx.entity().downgrade();
        Rc::new(move |value, _, cx| {
            let _ = screen.update(cx, |this, cx| this.change(cx, |search| set(search, value)));
        })
    }

    fn filters(&self, cx: &Context<Self>) -> Vec<Option<Filter>> {
        let search = &self.search;
        let entries = self
            .list
            .value
            .as_ref()
            .map_or(&[][..], |answer| &answer.entries);
        let one = |value: &Option<String>| vec![value.clone().unwrap_or_default()];
        let mut filters = vec![
            Some(Filter {
                label: copy::STATE,
                choices: vec![
                    Choice::new("all", copy::ALL, AssetIcon::Layers),
                    Choice::new("open", copy::OPEN, AssetIcon::GitPullRequestArrow),
                    Choice::new("closed", copy::CLOSED, AssetIcon::GitPullRequestClosed),
                    Choice::new("merged", copy::MERGED, AssetIcon::GitMerge),
                ],
                values: vec![search.state.clone()],
                pick: Self::pick(cx, |search, value| search.state = value.to_owned()),
            }),
            Some(Filter {
                label: copy::INVOLVEMENT,
                choices: vec![
                    Choice::new("reviewing", copy::REVIEW_REQUESTED, AssetIcon::Eye),
                    Choice::new("authored", copy::MINE, AssetIcon::PenLine),
                    Choice::new("all", copy::ALL, AssetIcon::Layers),
                ],
                values: vec![search.involvement.clone()],
                pick: Self::pick(cx, |search, value| search.involvement = value.to_owned()),
            }),
            None,
            Some(Filter {
                label: copy::ASSIGNED_TO_FILTER,
                choices: parts::named_choices(
                    copy::ANYONE,
                    model::assignees(entries),
                    search.assigned_to.as_slice(),
                    AssetIcon::UserRound,
                ),
                values: one(&search.assigned_to),
                pick: Self::pick(cx, |search, value| search.assigned_to = chosen(value)),
            }),
            Some(Filter {
                label: copy::AUTHOR,
                choices: parts::named_choices(
                    copy::ANYONE,
                    model::authors(entries),
                    search.author.as_slice(),
                    AssetIcon::UserRound,
                ),
                values: one(&search.author),
                pick: Self::pick(cx, |search, value| search.author = chosen(value)),
            }),
            Some(Filter {
                label: copy::LABELS,
                choices: parts::named_choices(
                    copy::ALL,
                    model::labels(entries),
                    &search.labels,
                    AssetIcon::Tag,
                ),
                values: if search.labels.is_empty() {
                    vec![String::new()]
                } else {
                    search.labels.clone()
                },
                pick: Self::pick(cx, |search, value| parts::toggle(&mut search.labels, value)),
            }),
            Some(Filter {
                label: copy::DRAFT,
                choices: vec![
                    Choice::new("", copy::ALL, AssetIcon::Layers),
                    Choice::new("only", copy::DRAFTS_ONLY, AssetIcon::GitPullRequestDraft),
                    Choice::new("hide", copy::HIDE_DRAFTS, AssetIcon::EyeOff),
                ],
                values: one(&search.draft),
                pick: Self::pick(cx, |search, value| search.draft = chosen(value)),
            }),
            Some(Filter {
                label: copy::REVIEW,
                choices: vec![
                    Choice::new("", copy::ALL, AssetIcon::Layers),
                    Choice::new("approved", copy::APPROVED, AssetIcon::CircleCheck),
                    Choice::new(
                        "changes-requested",
                        copy::CHANGES_REQUESTED,
                        AssetIcon::CircleX,
                    ),
                    Choice::new("undecided", copy::NEEDS_REVIEW, AssetIcon::Eye),
                    Choice::new("review-required", copy::REVIEW_REQUIRED, AssetIcon::Eye),
                    Choice::new("none", copy::NO_REVIEWS, AssetIcon::CircleDashed),
                ],
                values: one(&search.review),
                pick: Self::pick(cx, |search, value| search.review = chosen(value)),
            }),
            Some(Filter {
                label: copy::CHECKS,
                choices: vec![
                    Choice::new("", copy::ALL, AssetIcon::Layers),
                    Choice::new("passing", copy::PASSING, AssetIcon::CircleCheck),
                    Choice::new("failing", copy::FAILING, AssetIcon::CircleX),
                ],
                values: one(&search.checks),
                pick: Self::pick(cx, |search, value| search.checks = chosen(value)),
            }),
        ];
        let hosts = self
            .list
            .value
            .as_ref()
            .map_or(&[][..], |answer| &answer.providers);
        if hosts.len() > 1 || search.host.is_some() {
            let mut choices = vec![Choice::new("", copy::ALL_HOSTS, AssetIcon::Plug)];
            choices.extend(
                hosts
                    .iter()
                    .map(|it| Choice::new(&it.host, &it.host, AssetIcon::Server)),
            );
            filters.push(Some(Filter {
                label: copy::HOST,
                choices,
                values: one(&search.host),
                pick: Self::pick(cx, |search, value| search.host = chosen(value)),
            }));
        }
        filters
    }

    fn chips(&self, cx: &Context<Self>) -> Vec<Chip> {
        let mut search = self.search.clone();
        // The quick filter in force is seen above the list.
        if Quick::of(&search).is_some() {
            Quick::All.apply(&mut search);
        }
        let search = &search;
        let mut chips = Vec::new();
        let mut add = |key: &str, label: String, off: Box<dyn Fn(&mut Search)>| {
            let remove = Self::pick(cx, move |search, _| off(search));
            chips.push(Chip {
                key: key.to_owned(),
                label,
                remove: Rc::new(move |window, cx| remove("", window, cx)),
            });
        };
        match search.state.as_str() {
            "open" => {}
            state => {
                let label = match state {
                    "closed" => copy::CLOSED,
                    "merged" => copy::MERGED,
                    _ => copy::OPEN_CLOSED_MERGED,
                };
                add(
                    "state",
                    label.to_owned(),
                    Box::new(|it| it.state = Search::default().state),
                );
            }
        }
        if search.involvement != "all" {
            let label = match search.involvement.as_str() {
                "authored" => copy::MINE,
                _ => copy::REVIEW_REQUESTED,
            };
            add(
                "involvement",
                label.to_owned(),
                Box::new(|it| it.involvement = Search::default().involvement),
            );
        }
        if let Some(who) = &search.assigned_to {
            add(
                "assigned",
                copy::ASSIGNED_TO.replace("{who}", who),
                Box::new(|it| it.assigned_to = None),
            );
        }
        if let Some(author) = &search.author {
            add(
                "author",
                copy::AUTHOR_FILTER.replace("{author}", author),
                Box::new(|it| it.author = None),
            );
        }
        for label in &search.labels {
            let off = label.clone();
            add(
                &format!("label-{label}"),
                copy::LABEL_FILTER.replace("{label}", label),
                Box::new(move |it| it.labels.retain(|label| *label != off)),
            );
        }
        if let Some(draft) = &search.draft {
            let label = match draft.as_str() {
                "only" => copy::DRAFTS_ONLY,
                _ => copy::HIDE_DRAFTS,
            };
            add("draft", label.to_owned(), Box::new(|it| it.draft = None));
        }
        if let Some(review) = &search.review {
            let label = match review.as_str() {
                "approved" => copy::APPROVED,
                "changes-requested" => copy::CHANGES_REQUESTED,
                "undecided" => copy::NEEDS_REVIEW,
                "review-required" => copy::REVIEW_REQUIRED,
                _ => copy::NO_REVIEWS,
            };
            add("review", label.to_owned(), Box::new(|it| it.review = None));
        }
        if let Some(checks) = &search.checks {
            let result = match checks.as_str() {
                "passing" => copy::PASSING,
                _ => copy::FAILING,
            };
            add(
                "checks",
                copy::CHECKS_FILTER.replace("{result}", result),
                Box::new(|it| it.checks = None),
            );
        }
        if let Some(host) = &search.host {
            add("host", host.clone(), Box::new(|it| it.host = None));
        }
        chips
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> Div {
        let sorts = [
            (Sort::Ready, copy::MERGE_READINESS, AssetIcon::GitMerge),
            (Sort::Blocked, copy::BLOCKED_ON_ME, AssetIcon::UserLock),
            (Sort::Updated, copy::RECENTLY_UPDATED, AssetIcon::Clock),
            (
                Sort::Newest,
                copy::NEWEST_SHOWN,
                AssetIcon::CalendarArrowDown,
            ),
            (Sort::Oldest, copy::OLDEST_SHOWN, AssetIcon::CalendarArrowUp),
            (Sort::Largest, copy::LARGEST_SHOWN, AssetIcon::Maximize2),
            (Sort::Smallest, copy::SMALLEST_SHOWN, AssetIcon::Minimize2),
        ];
        let sorts = sorts
            .into_iter()
            .map(|(sort, label, glyph)| Choice::new(sort.name(), label, glyph))
            .collect();
        let mut buttons = Vec::new();
        if let Some(projects) = self.projects.as_ref().filter(|it| !it.is_empty()) {
            buttons.push(parts::project_button(
                projects,
                self.search.project.as_deref(),
                Self::pick(cx, |search, value| search.project = chosen(value)),
            ));
        }
        buttons.push(parts::choice_button(
            "list-sort",
            AssetIcon::ArrowDownUp,
            copy::SORT,
            copy::SORT_PULL_REQUESTS,
            sorts,
            self.search.sort.name().to_owned(),
            Self::pick(cx, |search, value| search.sort = Sort::parse(value)),
        ));
        buttons.push(parts::filter_button(copy::FILTER, self.filters(cx)));
        buttons.push(self.views_button(cx));
        buttons.push(
            IconButton::new("list-refresh", Icon::new(AssetIcon::RefreshCw))
                .label(copy::REFRESH)
                .variant(ButtonVariant::Outline)
                .loading(self.refreshing)
                .disabled(!self.connected)
                .on_click(cx.listener(|this, _, _, cx| this.refresh(cx)))
                .into_any_element(),
        );
        let field = div()
            .on_action(cx.listener(|this, _: &Escape, window, cx| this.clear_query(window, cx)))
            .child(
                InputField::new("list-search", self.input.clone())
                    .size(InputSize::Compact)
                    .icon(AssetIcon::Search)
                    .aria_label(copy::SEARCH_LABEL),
            );
        parts::toolbar(field, buttons)
    }

    fn quick_filters(&self, cx: &mut Context<Self>) -> AnyElement {
        let names_reviewers = (self.list.value.as_ref()).is_none_or(|it| it.names_reviewers());
        let filters = Quick::ALL
            .iter()
            .filter(|(_, quick)| *quick != Quick::NeedsMyReview || names_reviewers)
            .map(|(id, quick)| {
                let name = match quick {
                    Quick::All => copy::ALL,
                    Quick::NeedsMyReview => copy::NEEDS_MY_REVIEW,
                    Quick::NeedsReview => copy::NEEDS_REVIEW,
                    Quick::ChangesRequested => copy::CHANGES_REQUESTED,
                    Quick::Approved => copy::APPROVED,
                    Quick::Mine => copy::MINE,
                };
                (
                    *id,
                    model::count_label(name, self.counts.get(quick).copied()),
                )
            })
            .collect();
        let current = Quick::of(&self.search).map(Quick::name);
        let pick = Self::pick(cx, |search, id| {
            if let Some(quick) = Quick::parse(id) {
                quick.apply(search);
            }
        });
        parts::quick_filters(filters, current, pick)
    }

    fn body(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if !self.rows.rows.is_empty() {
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
        let empty = |id: &'static str, title: String| {
            Empty::new(id)
                .icon(AssetIcon::GitPullRequestArrow, EmptyMediaVariant::Icon)
                .title(title)
        };
        if !self.connected {
            return empty("list-offline", copy::NOT_CONNECTED.to_owned()).into_any_element();
        }
        if !self.can_read {
            return empty("list-refused", copy::NO_PERMISSION.to_owned()).into_any_element();
        }
        if self.projects.as_ref().is_some_and(Vec::is_empty) {
            return empty("list-no-projects", copy::NO_PROJECTS.to_owned())
                .description(copy::NO_PROJECTS_DESCRIPTION)
                .action(
                    Button::new("list-add-project")
                        .label(copy::ADD_PROJECT)
                        .icon(Icon::new(AssetIcon::Plus))
                        .size(ButtonSize::Sm)
                        .on_click(|_, _, cx| add_project::request(Start::Machine, cx)),
                )
                .into_any_element();
        }
        let query = shortened(self.search.query.trim());
        let Some(answer) = &self.list.value else {
            if let Some(error) = &self.list.error
                && !self.list.pending
            {
                return Failed::new("list-failed", copy::COULD_NOT_LOAD)
                    .description(readable_failure(error, copy::ERROR))
                    .retry_label(copy::RETRY)
                    .on_retry(cx.listener(|this, _, _, cx| this.load(cx)))
                    .into_any_element();
            }
            return if query.is_empty() {
                parts::ghost(&self.theme, 7, Some(copy::LOADING_PULL_REQUESTS.to_owned()))
            } else {
                let caption = copy::SEARCHING_HOSTS.replace("{query}", &query);
                parts::ghost(&self.theme, 5, Some(caption))
            };
        };
        let again = Button::new("list-check-again")
            .label(if self.refreshing {
                copy::CHECKING
            } else {
                copy::CHECK_AGAIN
            })
            .icon(Icon::new(AssetIcon::RefreshCw))
            .size(ButtonSize::Sm)
            .variant(ButtonVariant::Outline)
            .disabled(self.refreshing)
            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx)));
        let actions = div().flex().flex_wrap().justify_center().gap_2();
        let refused = answer.errors.iter().find_map(|error| {
            (error.reason.as_deref() == Some("repository-not-authorized"))
                .then(|| Some((error.repository.as_ref()?, &error.project_title)))
                .flatten()
        });
        if let Some((repository, project)) = refused {
            let description = copy::REPOSITORY_ACCESS_DESCRIPTION
                .replace("{repository}", repository)
                .replace("{project}", project);
            return empty(
                "list-no-access",
                copy::REPOSITORY_ACCESS_REQUIRED.to_owned(),
            )
            .description(description)
            .action(actions.child(again))
            .into_any_element();
        }
        if !query.is_empty() {
            let clear = Button::new("list-clear-search")
                .label(copy::CLEAR_SEARCH)
                .icon(Icon::new(AssetIcon::Search))
                .size(ButtonSize::Sm)
                .variant(ButtonVariant::Outline)
                .on_click(cx.listener(|this, _, window, cx| this.clear_query(window, cx)));
            return empty(
                "list-no-match",
                copy::NOTHING_MATCHES.replace("{query}", &query),
            )
            .description(copy::NOTHING_MATCHES_DESCRIPTION)
            .action(actions.child(clear).child(again))
            .into_any_element();
        }
        let quick = Quick::of(&self.search).filter(|quick| *quick != Quick::All);
        let mut others = self.search.clone();
        Quick::All.apply(&mut others);
        if let Some(quick) = quick.filter(|_| others.cleared() == others) {
            let title = match quick {
                Quick::NeedsMyReview => copy::NOTHING_FOR_ME,
                Quick::NeedsReview => copy::NOTHING_TO_REVIEW,
                Quick::ChangesRequested => copy::NO_CHANGES_REQUESTED,
                Quick::Approved => copy::NOTHING_APPROVED,
                Quick::Mine | Quick::All => copy::NOTHING_MINE,
            };
            let all = Button::new("list-show-all")
                .label(copy::SHOW_ALL)
                .size(ButtonSize::Sm)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.change(cx, |search| Quick::All.apply(search));
                }));
            return empty("list-empty-quick", title.to_owned())
                .action(actions.child(all).child(again))
                .into_any_element();
        }
        let filtered = self.search.cleared() != self.search;
        let project = self.project_title();
        let description = match (filtered, project) {
            (true, _) => copy::NO_MATCH_DESCRIPTION.to_owned(),
            (false, Some(project)) => copy::NEW_IN_PROJECT.replace("{project}", project),
            (false, None) => copy::NO_OPEN_DESCRIPTION.to_owned(),
        };
        let title = if filtered {
            copy::NO_PULL_REQUESTS_MATCH
        } else {
            copy::NO_OPEN_PULL_REQUESTS
        };
        let clear = filtered.then(|| {
            Button::new("list-clear-filters")
                .label(copy::CLEAR_ALL_FILTERS)
                .size(ButtonSize::Sm)
                .on_click(cx.listener(|this, _, _, cx| this.clear_filters(cx)))
        });
        empty("list-empty", title.to_owned())
            .description(description)
            .action(actions.children(clear).child(again))
            .into_any_element()
    }

    fn clear_filters(&mut self, cx: &mut Context<Self>) {
        self.change(cx, |search| *search = search.cleared());
    }

    fn project_title(&self) -> Option<&str> {
        let id = self.search.project.as_deref()?;
        let project = self.projects.as_ref()?.iter().find(|it| it.id == id)?;
        Some(&project.title)
    }

    /// What went wrong while older rows are still on screen, or in one project only.
    fn alert(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let answer = self.list.value.as_ref()?;
        let text = match &self.list.error {
            Some(error) => {
                copy::SHOWING_LAST.replace("{error}", &readable_failure(error, copy::ERROR))
            }
            None => {
                let error = answer.errors.first()?;
                if self.rows.rows.is_empty() && error.reason.is_some() {
                    return None;
                }
                format!("{}: {}", error.project_title, error.message)
            }
        };
        Some(
            Alert::new("list-error")
                .variant(AlertVariant::Warning)
                .description(text)
                .action(
                    Button::new("list-retry")
                        .label(copy::RETRY)
                        .size(ButtonSize::Xs)
                        .variant(ButtonVariant::Outline)
                        .loading(self.list.pending)
                        .on_click(cx.listener(|this, _, _, cx| this.load(cx))),
                )
                .into_any_element(),
        )
    }

    fn row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.rows.rows.get(index) else {
            return gpui_kit::Empty.into_any_element();
        };
        let content = match row {
            Row::Heading(role, count) => {
                let (label, glyph) = match role {
                    GroupRole::Authored => (copy::AUTHORED, AssetIcon::PenLine),
                    GroupRole::ReviewRequested => (copy::REVIEW_REQUESTED, AssetIcon::Eye),
                    GroupRole::Others => (copy::OTHERS, AssetIcon::Users),
                };
                let heading =
                    parts::group_heading(&self.theme, glyph, label.to_owned(), Some(*count));
                div()
                    .pt(px(if index == 0 { 0. } else { 8. }))
                    .child(heading)
                    .into_any_element()
            }
            Row::Entry(entry) => self.entry(entry, cx.entity().downgrade()),
            Row::LoadMore => div()
                .flex()
                .justify_center()
                .py_3()
                .child(
                    Button::new("list-more")
                        .label(copy::LOAD_MORE)
                        .size(ButtonSize::Sm)
                        .variant(ButtonVariant::Outline)
                        .on_click(cx.listener(|this, _, _, cx| this.load_more(cx))),
                )
                .into_any_element(),
            Row::Note(busy, text) => parts::note(&self.theme, *busy, text),
        };
        parts::column(div().pb(px(2.)).child(content)).into_any_element()
    }

    fn entry(&self, entry: &Entry, screen: WeakEntity<Self>) -> AnyElement {
        let theme = &self.theme;
        let quiet = theme.colors.muted_foreground;
        let id = format!("{}-{}-{}", entry.host, entry.repository, entry.number);
        let mut look = state_look(theme, &entry.state, entry.is_draft);
        let is_conflicting =
            entry.state == "open" && entry.mergeability.as_deref() == Some("conflicting");
        if is_conflicting {
            look.label = copy::CONFLICTS;
        }
        // The state stays readable: the warning sits on its corner.
        let badge = is_conflicting.then(|| {
            div()
                .absolute()
                .right(px(-4.))
                .bottom(px(-3.))
                .rounded_full()
                .bg(theme.colors.background)
                .child(icon(
                    AssetIcon::TriangleAlert,
                    10.,
                    theme.colors.warning_foreground,
                ))
        });
        let glyph = hinted(
            format!("row-state-{id}"),
            look.label,
            div()
                .relative()
                .child(icon(look.icon, 16., look.color))
                .children(badge),
        );

        let mut signals = Vec::new();
        if entry.visibility.as_deref() == Some("private") {
            let lock = icon(AssetIcon::Lock, 12., quiet);
            signals.push(hinted(format!("row-private-{id}"), copy::PRIVATE, lock));
        }
        let checks = match entry.checks_state.as_deref() {
            Some("passing") => Some(ChecksState::Passing),
            Some("failing") => Some(ChecksState::Failing),
            Some("pending") => Some(ChecksState::Pending),
            _ => None,
        };
        let review = match entry.review_decision.as_deref() {
            Some("approved") => Some(Outcome::Approved),
            Some("changes-requested") => Some(Outcome::ChangesRequested),
            _ => None,
        };
        let looks = checks
            .map(|state| ("checks", checks_look(theme, state)))
            .into_iter()
            .chain(review.map(|outcome| ("review", outcome_look(theme, outcome))));
        for (kind, look) in looks {
            let mark = icon(look.icon, 14., look.color);
            signals.push(hinted(format!("row-{kind}-{id}"), look.label, mark));
        }

        let mut meta = Vec::new();
        if let Some(count) = self.unsent.get(&code::review_key(&reference(entry))) {
            meta.push(
                div()
                    .flex_none()
                    .text_color(theme.colors.warning_foreground)
                    .child(copy::comments_waiting(*count))
                    .into_any_element(),
            );
        }
        if model::matched_elsewhere(entry, &self.search.text()) {
            meta.push(
                div()
                    .flex_none()
                    .px_1()
                    .rounded_full()
                    .border_1()
                    .border_color(theme.colors.border.opacity(0.6))
                    .text_size(theme.typography.text_3xs)
                    .child(copy::MATCHED_IN_DESCRIPTION)
                    .into_any_element(),
            );
        }
        let several_hosts = self
            .list
            .value
            .as_ref()
            .is_some_and(|answer| answer.providers.len() > 1);
        if several_hosts {
            let name = host_label(&entry.provider)
                .unwrap_or(&entry.host)
                .to_owned();
            meta.push(div().flex_none().child(name).into_any_element());
        }
        meta.push(parts::row_author(theme, &id, entry.author.as_ref()));
        meta.extend(parts::row_assignees(theme, &id, &entry.assignees));
        meta.push(
            div()
                .min_w_0()
                .truncate()
                .child(entry.repository.clone())
                .into_any_element(),
        );
        meta.extend(parts::row_labels(theme, &entry.labels, 3));

        let changed = entry.additions + entry.deletions > 0;
        let lines = RowLines {
            number: format!("#{}", entry.number),
            title: entry.title.clone(),
            signals: signals
                .into_iter()
                .map(IntoElement::into_any_element)
                .collect(),
            status: changed
                .then(|| diff_stat(theme, entry.additions, entry.deletions).into_any_element()),
            meta,
            age: relative_time(&entry.updated_at, self.fixed_now.unwrap_or_else(now_ms)),
        };
        let route = reference(entry).route();
        let name = format!("#{} {}", entry.number, entry.title);
        parts::list_row(
            theme,
            format!("row-{id}"),
            name,
            glyph.into_any_element(),
            lines,
            move |_, _, cx| {
                let _ = screen.update(cx, |this, cx| this.open_beside(&route, cx));
            },
        )
    }
}

impl PullRequestList {
    /// Opens the pull request at `route` in the panel beside the list.
    fn open_beside(&mut self, route: &str, cx: &mut Context<Self>) {
        let Some(target) = Target::from_route(&Route::parse(route)) else {
            return;
        };
        let theme = self.theme.clone();
        let detail = cx.new(|cx| PullRequestScreen::live(theme, Some(target), cx));
        self.detail_changes = Some(cx.observe(&detail, |this, detail, cx| {
            let Some((key, count)) = detail.read(cx).unsent() else {
                return;
            };
            if this.unsent.get(&key).copied().unwrap_or(0) != count {
                this.unsent.insert(key, count);
                this.unsent.retain(|_, count| *count > 0);
                cx.notify();
            }
        }));
        self.detail = Some(detail);
        self.detail_shown = true;
        cx.notify();
    }

    pub fn toggle_panel(&mut self, cx: &mut Context<Self>) {
        self.detail_shown = !self.detail_shown && self.detail.is_some();
        cx.notify();
    }

    /// The commands of the pull request in the panel.
    pub fn run_command(&mut self, command: &str, cx: &mut Context<Self>) {
        match command {
            "rightPanel.toggle" => self.toggle_panel(cx),
            _ if self.detail_shown => {
                if let Some(detail) = &self.detail {
                    detail.update(cx, |detail, cx| detail.run_command(command, cx));
                }
            }
            _ => {}
        }
    }
}

impl Kept for PullRequestList {
    fn leave(&mut self, _: &mut Context<Self>) {
        self.away = true;
        self.poll = None;
    }

    fn revisit(&mut self, cx: &mut Context<Self>) {
        self.away = false;
        self.load(cx);
    }
}

impl Render for PullRequestList {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.theme = Theme::installed(cx).clone();
        let chips = self.chips(cx);
        let screen = cx.entity().downgrade();
        let chips = parts::filter_chips(chips, move |_, _, cx| {
            let _ = screen.update(cx, |this, cx| this.clear_filters(cx));
        });
        let head = div()
            .flex()
            .flex_col()
            .gap_3()
            .pt_6()
            .pb_4()
            .child(self.toolbar(cx))
            .child(self.quick_filters(cx))
            .children(chips)
            .children(self.alert(cx));
        let toggle = IconButton::new("list-panel", Icon::new(AssetIcon::PanelRight))
            .label(copy::TOGGLE_PANEL)
            .variant(ButtonVariant::Ghost)
            .size(ButtonSize::IconSm)
            .disabled(self.detail.is_none())
            .on_click(cx.listener(|this, _, _, cx| this.toggle_panel(cx)));
        let list = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .pr(px(13.))
                    .child(div().flex_1().min_w_0().child(parts::header(
                        parts::PULL_REQUESTS,
                        self.search.project.as_deref(),
                    )))
                    .child(toggle),
            )
            .child(parts::column(head))
            .child(div().flex_1().min_h_0().child(self.body(cx)));
        // A narrow window has no room for both.
        let width = f32::from(window.viewport_size().width);
        let narrow = width <= 760.;
        let panel = self
            .detail
            .clone()
            .filter(|_| self.detail_shown)
            .map(|detail| {
                let panel = div()
                    .flex_none()
                    .min_h_0()
                    .border_l_1()
                    .border_color(self.theme.colors.border)
                    .child(detail);
                if narrow {
                    panel
                        .occlude()
                        .absolute()
                        .top(px(38.))
                        .bottom_0()
                        .right_0()
                        .w(px((width * 0.88).min(384.)))
                } else {
                    panel.w(px((width * 0.7).min(540.)))
                }
            });
        let dialog = self.view_dialog(&self.theme.clone(), window, cx);
        parts::page(&self.theme)
            .child(
                div()
                    .relative()
                    .flex()
                    .size_full()
                    .min_h_0()
                    .child(list)
                    .children(panel),
            )
            .children(dialog)
    }
}

fn chosen(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_owned())
}

fn shortened(query: &str) -> String {
    match query.char_indices().nth(48) {
        Some((end, _)) => format!("{}…", &query[..end]),
        None => query.to_owned(),
    }
}

fn reference(entry: &Entry) -> Reference {
    Reference {
        project_id: entry.project_id.clone(),
        host: Some(entry.host.clone()),
        repository: entry.repository.clone(),
        number: entry.number,
    }
}

fn recorded_fixture() -> Value {
    serde_json::from_str(include_str!("fixture.json")).unwrap_or(Value::Null)
}
