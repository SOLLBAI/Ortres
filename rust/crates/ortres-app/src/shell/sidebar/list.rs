//! The rows the sidebar draws, in order. Ported from the folder layout (`boringSidebarEnabled`,
//! the web default) of `Sidebar.tsx`, with `state/projectGrouping.ts` and `Sidebar.logic.ts`.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use ortres_client::locale_compare::locale_compare;
use ortres_client::store::{Row, ShellSnapshot};
use ortres_client::thread_sort::{
    PinnedThreadSortInput, SidebarThreadSortOrder, get_thread_sort_timestamp,
    sort_pinned_threads_by_order_key, sort_settled_threads, to_sortable_timestamp,
};
use ortres_client::thread_tag_filter::{
    FilterableLineage, FilterableThread, TagFilteredEnvironment, hidden_thread_keys, thread_key,
};
use ortres_shared::palette_search::{
    ThreadSearchOptions, ThreadSearchSubject, fold_search_query, rank_search_items,
    score_thread_search,
};
use serde_json::Value;

use super::flat::{self, Inbox};
use super::groups::{ProjectSort, SCRATCH, group_order, groups};
use super::icon::ProjectIcon;
use super::model::{self, Section, Status, field};
use super::search::{opens, pull_requests};
use crate::screens::settings::providers::driver_label;

fn providers_of(config: Option<&Value>) -> impl Iterator<Item = &Value> {
    config
        .and_then(|config| config.get("providers")?.as_array())
        .into_iter()
        .flatten()
}

/// `humanizeSlug`
fn humanize(slug: &str) -> String {
    let mut name = String::new();
    let mut previous = ' ';
    for next in slug.chars() {
        let next = if matches!(next, '_' | '-') { ' ' } else { next };
        if previous.is_lowercase() && next.is_uppercase() {
            name.push(' ');
            previous = ' ';
        }
        if previous.is_alphanumeric() || next == ' ' {
            name.push(next);
        } else {
            name.extend(next.to_uppercase());
        }
        previous = next;
    }
    name.trim().to_owned()
}

/// `resolveProviderInstanceDisplayName`: a provider without a name of its own goes by its
/// harness, or by its id where it is not the harness's first.
pub fn instance_name(provider: &Value) -> Option<String> {
    let id = field(provider, "instanceId")?;
    let driver = field(provider, "driver")?;
    let own = field(provider, "displayName")
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let known = driver_label(driver);
    let kind = if known == driver {
        humanize(driver)
    } else {
        known.to_owned()
    };
    if let Some(own) = own.filter(|own| *own != kind) {
        return Some(own.to_owned());
    }
    if id != driver {
        let name = humanize(id);
        if !name.is_empty() {
            return Some(name);
        }
    }
    Some(own.map_or(kind, str::to_owned))
}

/// The server settings the list reads (`ServerConfig`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    /// Snooze and settle are only honoured once the server has said what it supports.
    pub loaded: bool,
    /// `None` while the tag filter is off.
    pub hidden_tags: Option<Vec<String>>,
    /// The shown name of each provider instance.
    pub providers: HashMap<String, String>,
    /// The driver of each provider instance, which picks its mark.
    pub drivers: HashMap<String, String>,
    /// The shown name of each model, by provider instance and slug.
    pub models: HashMap<(String, String), String>,
    /// `sidebarProjectGroupingMode` is "separate".
    pub separate_projects: bool,
    /// `sidebarProjectSortOrder`.
    pub project_sort: ProjectSort,
    /// The projects on `defaultThreadEnvironmentId`, which a shared folder opens first.
    pub preferred_projects: HashSet<String>,
    /// `boringSidebarEnabled` is off: no project folders.
    pub flat: bool,
    /// `boringSidebarMultilineRows`: folder rows carry the card's second line.
    pub multiline_rows: bool,
}

impl Settings {
    /// `hiddenThreadTagsAtom`.
    pub fn read(config: Option<&Value>, preferences: &Value) -> Self {
        let settings = config.and_then(|config| config.get("settings"));
        let hidden_tags = settings
            .filter(|settings| settings.get("hideTaggedThreads") == Some(&Value::Bool(true)))
            .and_then(|settings| settings.get("hiddenThreadTags")?.as_array())
            .map(|tags| {
                tags.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|tag| !tag.is_empty())
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .filter(|tags| !tags.is_empty());
        Self {
            loaded: config.is_some(),
            hidden_tags,
            providers: providers_of(config)
                .filter_map(|provider| {
                    let id = field(provider, "instanceId")?;
                    Some((id.to_owned(), instance_name(provider)?))
                })
                .collect(),
            drivers: config
                .and_then(|config| config.get("providers")?.as_array())
                .into_iter()
                .flatten()
                .filter_map(|provider| {
                    let id = field(provider, "instanceId")?;
                    Some((id.to_owned(), field(provider, "driver")?.to_owned()))
                })
                .collect(),
            models: config
                .and_then(|config| config.get("providers")?.as_array())
                .into_iter()
                .flatten()
                .filter_map(|provider| {
                    let id = field(provider, "instanceId")?;
                    Some((id, provider.get("models")?.as_array()?))
                })
                .flat_map(|(id, models)| {
                    models.iter().filter_map(move |model| {
                        let key = (id.to_owned(), field(model, "slug")?.to_owned());
                        Some((key, field(model, "name")?.to_owned()))
                    })
                })
                .collect(),
            separate_projects: preferences
                .get("sidebarProjectGroupingMode")
                .and_then(Value::as_str)
                == Some("separate"),
            project_sort: ProjectSort::read(preferences),
            preferred_projects: HashSet::new(),
            // The web turns folders on once for settings saved before they were the default.
            flat: preferences.get("boringSidebarEnabled") == Some(&Value::Bool(false))
                && preferences.get("projectFoldersDefaultApplied") != Some(&Value::Bool(false)),
            multiline_rows: preferences.get("boringSidebarMultilineRows")
                == Some(&Value::Bool(true)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadGroup {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadRow {
    pub id: String,
    pub title: String,
    pub group: Option<ThreadGroup>,
    /// `null` until the provider list is known.
    pub provider: Option<String>,
    pub driver: Option<String>,
    /// The provider instance, and the name its session gave.
    pub instance: Option<String>,
    pub session_provider: Option<String>,
    pub section: Section,
    pub status: Status,
    pub unread: bool,
    pub woke: bool,
    /// The agent is working on a goal.
    pub goal: bool,
    pub can_archive: bool,
    pub can_snooze: bool,
    pub has_completed_run: bool,
    pub pinned: bool,
    pub activity_ms: Option<i64>,
    pub wake_ms: Option<i64>,
    /// Since when it has been working or waiting.
    pub since_ms: Option<i64>,
    pub project_icon: ProjectIcon,
    pub profile: Option<String>,
    /// The linked issues and pull requests, as the server lists them.
    pub issues: Vec<Value>,
    pub pull_requests: Vec<Value>,
    pub card: Card,
}

/// The lines of the hover card.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Card {
    pub project: Option<String>,
    pub branch: Option<String>,
    pub worktree: Option<String>,
    pub model: Option<String>,
    /// The last run failed; `true` for a usage limit.
    pub error: Option<bool>,
}

/// The dot on a closed project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dot {
    Attention,
    Failed,
    Unread,
    Working,
}

/// How a thread's row is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// One line: in a project folder, or a search result.
    Plain,
    /// One line behind the project's icon (`slim`).
    Slim,
    /// Project, title and checkout on their own lines (`card`).
    Card,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shelf {
    Working,
    Settled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Project {
        key: String,
        title: String,
        collapsed: bool,
        pinned: bool,
        /// Not for the threads without a project.
        can_pin: bool,
        project_ids: Vec<String>,
        root: String,
        icon: ProjectIcon,
        /// Threads a closed project does not show.
        hidden: usize,
        dot: Option<Dot>,
    },
    Group {
        id: String,
        name: String,
        /// The first thread of the group, which a menu action is sent through.
        thread_id: String,
        collapsed: bool,
        count: usize,
        dot: Option<Dot>,
    },
    Snoozed {
        count: usize,
        expanded: bool,
    },
    /// Loads a project's older settled threads, which the server left out of the shell.
    Older {
        /// Names the pages read for these projects.
        scope: String,
        project_ids: Vec<String>,
        count: u64,
    },
    Thread {
        row: ThreadRow,
        /// Inside a project, indented under it.
        nested: bool,
        kind: Kind,
    },
    Shelf {
        shelf: Shelf,
        count: usize,
        expanded: bool,
    },
    Recent {
        count: usize,
    },
    /// Shows more settled threads.
    More {
        count: usize,
        /// The projects whose older threads the server holds back.
        project_ids: Vec<String>,
    },
}

/// What only the list without folders reads.
#[derive(Default)]
pub struct Flat<'a> {
    /// `sidebarWorkingShelfEnabled`
    pub working_shelf: bool,
    pub working_expanded: bool,
    pub settled_expanded: bool,
    pub settled_count: usize,
    pub inbox: Option<&'a Inbox>,
}

#[derive(Default)]
pub struct View<'a> {
    pub collapsed: Option<&'a HashSet<String>>,
    /// The chosen projects; empty for all of them.
    pub scope: &'a [String],
    pub snoozed_expanded: bool,
    pub query: &'a str,
    pub open_thread: Option<&'a str>,
    /// Every connected environment, when there are several.
    pub machines: &'a [String],
    pub flat: Flat<'a>,
}

#[derive(Default)]
pub struct List {
    pub entries: Vec<Entry>,
    /// Every project that can be chosen, as (key, title), in the order of the folders.
    pub projects: Vec<(String, String)>,
    /// When the next snoozed thread wakes.
    pub next_wake_ms: Option<i64>,
    /// Changes whenever the server's older counts can have.
    pub older_key: u64,
    /// The cards use different providers, so each names its own.
    pub shows_card_providers: bool,
}

impl ThreadRow {
    /// Names the provider from `config`, the settings of the environment the thread is on.
    pub fn name_provider(&mut self, config: &Value) {
        let Some(instance) = self.instance.as_deref() else {
            return;
        };
        let provider = providers_of(Some(config))
            .find(|provider| field(provider, "instanceId") == Some(instance));
        self.provider = provider
            .and_then(instance_name)
            .or_else(|| self.session_provider.clone());
        self.driver = provider.and_then(|provider| field(provider, "driver").map(str::to_owned));
    }
}

/// `isOlderSettledThreadShell`, for a row the sidebar lists.
fn is_older(thread: &Row, before_ms: i64) -> bool {
    thread.str("settledOverride") == Some("settled")
        && to_sortable_timestamp(thread.str("settledAt")).is_some_and(|at| at < before_ms)
}

/// `olderSettledCountKey`: removals, and the listed rows that are or could become older.
fn older_key(snapshot: &ShellSnapshot, before_ms: i64) -> u64 {
    let mut rows: Vec<(&str, Option<&str>, bool)> = snapshot
        .threads
        .iter()
        .filter(|thread| model::is_listed(thread))
        .filter_map(|thread| {
            let older = is_older(thread, before_ms);
            let created = to_sortable_timestamp(thread.str("createdAt"));
            (older || created.is_some_and(|at| at < before_ms))
                .then(|| (thread.id(), thread.str("projectId"), older))
        })
        .collect();
    rows.sort_unstable();
    let mut hasher = DefaultHasher::new();
    (snapshot.removals, rows).hash(&mut hasher);
    hasher.finish()
}

/// `countFolderOlderSettledThreads`: the server's counts less the older rows held, per group.
fn unloaded_older(
    snapshot: &ShellSnapshot,
    visible: &[&Row],
    group_of: &HashMap<String, usize>,
    groups: usize,
) -> Vec<(u64, Vec<String>)> {
    let mut out = vec![(0u64, Vec::new()); groups];
    let Some(older) = &snapshot.older_settled else {
        return out;
    };
    let before_ms = to_sortable_timestamp(Some(&older.before)).unwrap_or_default();
    for (project, &index) in group_of {
        if let Some((count, projects)) = out.get_mut(index) {
            *count += older.counts.get(project.as_str()).copied().unwrap_or(0);
            projects.push(project.clone());
        }
    }
    for thread in visible.iter().filter(|thread| is_older(thread, before_ms)) {
        let project = thread.str("projectId").unwrap_or_default();
        if let Some((count, _)) = group_of.get(project).and_then(|&index| out.get_mut(index)) {
            *count = count.saturating_sub(1);
        }
    }
    for (_, projects) in &mut out {
        projects.sort_unstable();
    }
    out
}

/// The threads the tag filter hides (`hiddenThreadKeysAtom`).
fn hidden_by_tags(threads: &[Row], hidden_tags: &[String]) -> HashSet<String> {
    let text = |value: Option<&str>| value.map(str::to_owned);
    let threads = threads
        .iter()
        .map(|thread| {
            let lineage = thread.get("lineage");
            let get = |key| lineage.and_then(|lineage| lineage.get(key));
            FilterableThread {
                id: thread.id().to_owned(),
                lineage: FilterableLineage {
                    parent_thread_id: text(get("parentThreadId").and_then(Value::as_str)),
                    relationship_to_parent: text(
                        get("relationshipToParent").and_then(Value::as_str),
                    ),
                    side_chat: get("sideChat").and_then(Value::as_bool),
                    workflow_step: get("workflowStep").and_then(Value::as_bool),
                },
                tags: Some(model::tags(thread).map(str::to_owned).collect()),
                delegated_from: None,
            }
        })
        .collect();
    hidden_thread_keys(
        &[TagFilteredEnvironment {
            environment_id: String::new(),
            threads,
            hidden_tags: Some(hidden_tags.to_vec()),
        }],
        &HashSet::new(),
        &HashSet::new(),
        None,
    )
}

/// The threads that have a row of their own anywhere in the list.
fn visible_threads<'a>(
    threads: &'a [Row],
    environment_id: &str,
    machines: &[String],
    settings: &Settings,
) -> Vec<&'a Row> {
    let hidden = settings
        .hidden_tags
        .as_deref()
        .map(|tags| hidden_by_tags(threads, tags))
        .unwrap_or_default();
    let live: HashSet<&str> = threads
        .iter()
        .filter(|thread| thread.str("archivedAt").is_none())
        .map(Row::id)
        .collect();
    threads
        .iter()
        .filter(|thread| {
            // A task delegated here from a thread the list shows sits under that thread.
            let under_parent = thread.get("delegatedFrom").is_some_and(|from| {
                field(from, "environmentId")
                    .is_some_and(|id| id == environment_id || machines.iter().any(|it| it == id))
                    && field(from, "threadId").is_some_and(|id| live.contains(id))
            });
            model::is_listed(thread)
                && !under_parent
                && (hidden.is_empty() || !hidden.contains(&thread_key("", thread.id())))
        })
        .collect()
}

pub struct Builder<'a> {
    providers: &'a HashMap<String, String>,
    drivers: &'a HashMap<String, String>,
    models: &'a HashMap<(String, String), String>,
    projects: &'a [Row],
    pub requests: HashMap<&'a str, model::SubagentRequest>,
    now_ms: i64,
}

impl Builder<'_> {
    pub fn row(&self, thread: &Row, section: Section) -> ThreadRow {
        let request = self.requests.get(thread.id()).copied();
        let session_provider = thread
            .get("runtime")
            .and_then(|runtime| field(runtime, "providerName"));
        let instance = thread
            .get("runtime")
            .and_then(|runtime| field(runtime, "providerInstanceId"))
            .or_else(|| field(thread.get("modelSelection")?, "instanceId"));
        let held = thread
            .str("projectId")
            .and_then(|id| self.projects.iter().find(|project| project.id() == id));
        let project = held.and_then(|project| project.str("title"));
        let status = model::row_status(thread, request);
        let run = model::latest_run(thread);
        let since = match status {
            Status::Preparing | Status::Working => run
                .as_ref()
                .and_then(|run| run.started_at.or(run.requested_at)),
            Status::Waiting => run.as_ref().and_then(|run| run.completed_at),
            _ => None,
        };
        let list = |key: &str| {
            let list = thread.get(key).and_then(Value::as_array);
            list.cloned().unwrap_or_default()
        };
        let model = thread
            .get("modelSelection")
            .and_then(|selection| field(selection, "model"))
            .map(|slug| {
                let key = (instance.unwrap_or_default().to_owned(), slug.to_owned());
                self.models
                    .get(&key)
                    .map_or(slug, String::as_str)
                    .to_owned()
            });
        let error = thread.get("runtime").and_then(|runtime| {
            field(runtime, "lastError")?;
            Some(field(runtime, "lastErrorClass") == Some("usage_limit"))
        });
        ThreadRow {
            card: Card {
                project: project.map(str::to_owned),
                branch: thread.str("branch").map(str::to_owned),
                worktree: thread.str("worktreePath").map(str::to_owned),
                model,
                error,
            },
            id: thread.id().to_owned(),
            title: thread
                .str("title")
                .unwrap_or_default()
                .replace(['\n', '\r'], " "),
            group: thread
                .get("group")
                .filter(|group| !group.is_null())
                .and_then(|group| {
                    Some(ThreadGroup {
                        id: field(group, "id")?.to_owned(),
                        name: field(group, "name")?.to_owned(),
                    })
                }),
            provider: instance
                .and_then(|id| self.providers.get(id).cloned())
                .or_else(|| session_provider.map(str::to_owned)),
            driver: instance.and_then(|id| self.drivers.get(id).cloned()),
            instance: instance.map(str::to_owned),
            session_provider: session_provider.map(str::to_owned),
            section,
            status,
            since_ms: to_sortable_timestamp(since),
            project_icon: held.map(ProjectIcon::of).unwrap_or_default(),
            profile: thread.str("agentProfileId").map(str::to_owned),
            issues: list("issues"),
            pull_requests: list("pullRequests"),
            unread: model::has_unseen_completion(thread),
            woke: model::is_woke(thread, request, self.now_ms),
            goal: thread.get("goal").and_then(|goal| field(goal, "status")) == Some("active"),
            can_archive: model::can_archive(thread),
            can_snooze: model::can_snooze(thread, request, self.now_ms),
            has_completed_run: model::has_completed_run(thread),
            pinned: thread.str("pinnedAt").is_some(),
            activity_ms: model::activity_ms(
                &model::timestamp_input(thread),
                section == Section::Settled,
            ),
            wake_ms: (section == Section::Snoozed)
                .then(|| model::snoozed_until(thread, request, self.now_ms))
                .flatten(),
        }
    }
}

/// `resolveSidebarFolderDot`.
fn folder_dot(rows: &[ThreadRow]) -> Option<Dot> {
    let any = |matches: fn(&ThreadRow) -> bool| rows.iter().any(matches);
    if any(|row| {
        matches!(
            row.status,
            Status::Input | Status::Approval | Status::Request | Status::Limited
        )
    }) {
        Some(Dot::Attention)
    } else if any(|row| row.status == Status::Failed) {
        Some(Dot::Failed)
    } else if any(|row| row.status == Status::Ready && row.unread) {
        Some(Dot::Unread)
    } else if any(|row| matches!(row.status, Status::Working | Status::Preparing)) {
        Some(Dot::Working)
    } else {
        None
    }
}

/// Brings each group's threads together under a heading at the first member's place.
fn group_entries(entries: Vec<Entry>, collapsed: Option<&HashSet<String>>) -> Vec<Entry> {
    let mut order = Vec::new();
    let mut names: HashMap<String, String> = HashMap::new();
    let mut first: HashMap<String, usize> = HashMap::new();
    let mut members: HashMap<String, Vec<Entry>> = HashMap::new();
    let mut member_rows: HashMap<String, Vec<ThreadRow>> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        let Entry::Thread { row, .. } = entry else {
            continue;
        };
        let Some(group) = &row.group else {
            continue;
        };
        if !first.contains_key(&group.id) {
            order.push(group.id.clone());
            names.insert(group.id.clone(), group.name.clone());
            first.insert(group.id.clone(), index);
        }
        members
            .entry(group.id.clone())
            .or_default()
            .push(entry.clone());
        member_rows
            .entry(group.id.clone())
            .or_default()
            .push(row.clone());
    }
    if order.is_empty() {
        return entries;
    }
    let mut grouped = Vec::with_capacity(entries.len());
    for (index, entry) in entries.into_iter().enumerate() {
        if let Entry::Thread { row, .. } = &entry
            && let Some(group) = &row.group
        {
            if first.get(&group.id) == Some(&index) {
                let key = format!("group:{}", group.id);
                let closed = collapsed.is_some_and(|collapsed| collapsed.contains(&key));
                let rows = member_rows.remove(&group.id).unwrap_or_default();
                let count = rows.len();
                let thread_id = rows
                    .first()
                    .map(|row| row.id.clone())
                    .unwrap_or_default();
                grouped.push(Entry::Group {
                    id: group.id.clone(),
                    name: names.get(&group.id).cloned().unwrap_or_default(),
                    thread_id,
                    collapsed: closed,
                    count,
                    dot: folder_dot(&rows),
                });
                if !closed {
                    grouped.extend(members.remove(&group.id).unwrap_or_default());
                }
            }
            continue;
        }
        grouped.push(entry);
    }
    grouped
}

pub fn build(
    snapshot: &ShellSnapshot,
    environment_id: &str,
    settings: &Settings,
    view: &View<'_>,
    now_ms: i64,
    no_project: &str,
) -> List {
    let builder = Builder {
        providers: &settings.providers,
        drivers: &settings.drivers,
        models: &settings.models,
        projects: &snapshot.projects,
        requests: model::subagent_requests(&snapshot.threads),
        now_ms,
    };
    let all = visible_threads(&snapshot.threads, environment_id, view.machines, settings);
    let (mut groups, group_of) = groups(
        &snapshot.projects,
        &all,
        no_project,
        settings.separate_projects,
        settings.project_sort,
        &settings.preferred_projects,
    );
    let in_scope = |key: &str| view.scope.is_empty() || view.scope.iter().any(|it| it == key);
    let visible: Vec<&Row> = all
        .into_iter()
        .filter(|thread| {
            let group = group_of
                .get(thread.str("projectId").unwrap_or_default())
                .and_then(|&index| groups.get(index));
            view.scope.is_empty() || group.is_some_and(|group| in_scope(&group.key))
        })
        .collect();
    let mut order: Vec<_> = groups.iter().filter(|group| !group.archived).collect();
    order.sort_by(|a, b| group_order(a, b));
    let projects = order
        .into_iter()
        .map(|group| (group.key.clone(), group.title.clone()))
        .collect();

    let mut pinned = Vec::new();
    let mut snoozed = Vec::new();
    let mut sectioned = Vec::with_capacity(visible.len());
    for &thread in &visible {
        let request = builder.requests.get(thread.id()).copied();
        let wake = settings
            .loaded
            .then(|| model::snoozed_until(thread, request, now_ms))
            .flatten();
        let section = if let Some(wake) = wake {
            snoozed.push((wake, thread));
            Section::Snoozed
        } else if settings.loaded && thread.str("settledOverride") == Some("settled") {
            Section::Settled
        } else if thread.str("pinnedAt").is_some() {
            let input = PinnedThreadSortInput {
                id: thread.id().to_owned(),
                created_at: thread.str("createdAt").unwrap_or_default().to_owned(),
                pin_order_key: thread.str("pinOrderKey").map(str::to_owned),
                environment_id: Some(environment_id.to_owned()),
            };
            pinned.push((input, thread));
            Section::Pinned
        } else {
            Section::Active
        };
        sectioned.push((thread, section));
    }
    snoozed.sort_by_key(|(wake, _)| *wake);
    let next_wake_ms = snoozed.first().map(|(wake, _)| *wake);

    let older_key = snapshot.older_settled.as_ref().map_or(0, |older| {
        let before = to_sortable_timestamp(Some(&older.before)).unwrap_or_default();
        older_key(snapshot, before)
    });
    let query = fold_search_query(view.query);
    if !query.is_empty() {
        return List {
            entries: search(&builder, &query, &sectioned, &pinned),
            projects,
            next_wake_ms,
            older_key,
            ..List::default()
        };
    }

    let older = unloaded_older(snapshot, &visible, &group_of, groups.len());
    for &(thread, section) in &sectioned {
        let Some(&index) = group_of.get(thread.str("projectId").unwrap_or_default()) else {
            continue;
        };
        match section {
            Section::Active => groups[index].active.push(thread),
            Section::Settled => groups[index].settled.push(thread),
            Section::Pinned | Section::Snoozed => {}
        }
    }

    if settings.flat {
        let section_of = |wanted: Section| {
            let rows = sectioned
                .iter()
                .filter(move |(_, section)| *section == wanted);
            rows.map(|&(thread, _)| thread).collect::<Vec<_>>()
        };
        let scoped = older
            .iter()
            .zip(&groups)
            .filter(|(_, group)| in_scope(&group.key));
        let unloaded = scoped.clone().map(|((count, _), _)| *count).sum();
        let older_projects = scoped
            .flat_map(|((_, projects), _)| projects.clone())
            .collect();
        let entries = flat::entries(flat::Input {
            builder: &builder,
            view,
            environment_id,
            pinned: sort_pinned_threads_by_order_key(&pinned, |(input, _)| input)
                .into_iter()
                .map(|&(_, thread)| thread)
                .collect(),
            snoozed: snoozed.iter().map(|&(_, thread)| thread).collect(),
            active: section_of(Section::Active),
            settled: section_of(Section::Settled),
            unloaded,
            older_projects,
        });
        return List {
            entries: group_entries(entries, view.collapsed),
            projects,
            next_wake_ms,
            older_key,
            ..List::default()
        };
    }

    let thread_entry = |row, kind| Entry::Thread {
        row,
        nested: false,
        kind,
    };
    let mut entries: Vec<Entry> = sort_pinned_threads_by_order_key(&pinned, |(input, _)| input)
        .into_iter()
        .map(|&(_, thread)| thread_entry(builder.row(thread, Section::Pinned), Kind::Card))
        .collect();

    let mut groups: Vec<_> = groups.into_iter().zip(older).collect();
    groups.sort_by(|(a, _), (b, _)| group_order(a, b));
    for (mut group, (older_count, project_ids)) in groups {
        if !in_scope(&group.key) {
            continue;
        }
        // A project whose every thread is older still gets a folder to load them from.
        let kept = !group.archived && (group.pinned || older_count > 0);
        if group.active.is_empty() && group.settled.is_empty() && !kept {
            continue;
        }
        group.active.sort_by(|a, b| {
            model::send_ms(b)
                .cmp(&model::send_ms(a))
                .then_with(|| locale_compare(a.id(), b.id()))
        });
        let settled: Vec<_> = group
            .settled
            .iter()
            .map(|&thread| (model::timestamp_input(thread), thread))
            .collect();
        let mut rows: Vec<ThreadRow> = group
            .active
            .iter()
            .map(|thread| builder.row(thread, Section::Active))
            .collect();
        rows.extend(
            sort_settled_threads(&settled, |(input, _)| input)
                .into_iter()
                .map(|&(_, thread)| builder.row(thread, Section::Settled)),
        );
        // Newest activity first; a stable sort keeps the order above for ties.
        rows.sort_by_key(|row| std::cmp::Reverse(row.activity_ms.unwrap_or(0)));
        let collapsed = view
            .collapsed
            .is_some_and(|collapsed| collapsed.contains(&group.key));
        let (mut dot, mut hidden) = (None, 0);
        if collapsed {
            // A closed project still shows the open thread.
            let (open, rest): (Vec<_>, Vec<_>) = rows
                .into_iter()
                .partition(|row| view.open_thread == Some(row.id.as_str()));
            dot = folder_dot(&rest);
            hidden = rest.len();
            rows = open;
        }
        let icon = project_ids
            .first()
            .and_then(|id| snapshot.projects.iter().find(|project| project.id() == id))
            .map(ProjectIcon::of)
            .unwrap_or_default();
        entries.push(Entry::Project {
            icon,
            can_pin: group.key != SCRATCH,
            key: group.key,
            title: group.title,
            collapsed,
            pinned: group.pinned,
            project_ids: group.project_ids,
            root: group.root,
            hidden,
            dot,
        });
        entries.extend(rows.into_iter().map(|row| Entry::Thread {
            row,
            nested: true,
            kind: Kind::Plain,
        }));
        if !collapsed && older_count > 0 {
            entries.push(Entry::Older {
                scope: project_ids.join("\n"),
                project_ids,
                count: older_count,
            });
        }
    }

    if !snoozed.is_empty() {
        entries.push(Entry::Snoozed {
            count: snoozed.len(),
            expanded: view.snoozed_expanded,
        });
        entries.extend(
            snoozed
                .iter()
                .filter(|(_, thread)| {
                    view.snoozed_expanded || view.open_thread == Some(thread.id())
                })
                .map(|&(_, thread)| {
                    thread_entry(builder.row(thread, Section::Snoozed), Kind::Slim)
                }),
        );
    }
    List {
        entries: group_entries(entries, view.collapsed),
        projects,
        next_wake_ms,
        older_key,
        ..List::default()
    }
}

/// `searchSidebarThreads`, the title matches: ranked as the command palette ranks threads.
fn search(
    builder: &Builder<'_>,
    query: &str,
    sectioned: &[(&Row, Section)],
    pinned: &[(PinnedThreadSortInput, &Row)],
) -> Vec<Entry> {
    // The web app ranks pinned, active, snoozed and then settled rows; ties keep that order.
    let order: HashMap<&str, usize> = sort_pinned_threads_by_order_key(pinned, |(input, _)| input)
        .into_iter()
        .enumerate()
        .map(|(index, (_, thread))| (thread.id(), index))
        .collect();
    let mut rows = sectioned.to_vec();
    rows.sort_by_cached_key(|&(thread, section)| {
        let rank = match section {
            Section::Pinned => 0,
            Section::Active => 1,
            Section::Snoozed => 2,
            Section::Settled => 3,
        };
        let at = order.get(thread.id()).copied().unwrap_or(0);
        (rank, at, std::cmp::Reverse(model::send_ms(thread)))
    });
    let subjects: Vec<(ThreadSearchSubject, &Row, Section)> = rows
        .into_iter()
        .map(|(thread, section)| (subject(thread), thread, section))
        .collect();
    rank_search_items(&subjects, |(subject, _, _), typos| {
        let options = ThreadSearchOptions {
            typos,
            picks: false,
        };
        score_thread_search(query, subject, builder.now_ms as f64, options)
    })
    .into_iter()
    .map(|found| {
        let &(_, thread, section) = found.item;
        Entry::Thread {
            row: builder.row(thread, section),
            nested: false,
            kind: Kind::Plain,
        }
    })
    .collect()
}

/// `threadSearchSubject` without a project title or environment label, as the sidebar asks.
fn subject(thread: &Row) -> ThreadSearchSubject {
    ThreadSearchSubject {
        id: Some(thread.id().to_owned()),
        title: thread.str("title").unwrap_or_default().to_owned(),
        branch: thread.str("branch").map(str::to_owned),
        project_title: None,
        environment_label: None,
        pull_requests: pull_requests(thread),
        activity_at: get_thread_sort_timestamp(
            &model::sort_input(thread),
            SidebarThreadSortOrder::UpdatedAt,
        )
        .map(|at| at as f64),
        opens: opens(thread),
    }
}
