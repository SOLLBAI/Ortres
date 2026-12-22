//! The rows the sidebar draws, in order. Ported from the folder layout (`boringSidebarEnabled`,
//! the web default) of `Sidebar.tsx`, with `state/projectGrouping.ts` and `Sidebar.logic.ts`.

use std::collections::{HashMap, HashSet};

use ortres_client::locale_compare::locale_compare;
use ortres_client::store::{Row, ShellSnapshot};
use ortres_client::thread_sort::{
    PinnedThreadSortInput, sort_pinned_threads_by_order_key, sort_settled_threads,
};
use ortres_client::thread_tag_filter::{
    FilterableLineage, FilterableThread, TagFilteredEnvironment, hidden_thread_keys, thread_key,
};
use serde_json::Value;

use super::groups::{group_order, groups};
use super::model::{self, Section, Status, field};
use super::search;

/// The server settings the list reads (`ServerConfig`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    /// Snooze and settle are only honoured once the server has said what it supports.
    pub loaded: bool,
    /// `None` while the tag filter is off.
    pub hidden_tags: Option<Vec<String>>,
}

impl Settings {
    /// `hiddenThreadTagsAtom`.
    pub fn read(config: Option<&Value>) -> Self {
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
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadRow {
    pub id: String,
    pub title: String,
    pub section: Section,
    pub status: Status,
    pub unread: bool,
    pub woke: bool,
    /// The agent is working on a goal.
    pub goal: bool,
    pub can_archive: bool,
    pub activity_ms: Option<i64>,
    pub wake_ms: Option<i64>,
}

/// The dot on a closed project.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dot {
    Attention,
    Failed,
    Unread,
    Working,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    Project {
        key: String,
        title: String,
        collapsed: bool,
        /// Threads a closed project does not show.
        hidden: usize,
        dot: Option<Dot>,
    },
    Snoozed {
        count: usize,
        expanded: bool,
    },
    Thread {
        row: ThreadRow,
        /// Inside a project, indented under it.
        nested: bool,
    },
}

#[derive(Default)]
pub struct View<'a> {
    pub collapsed: Option<&'a HashSet<String>>,
    pub snoozed_expanded: bool,
    pub query: &'a str,
    pub open_thread: Option<&'a str>,
}

#[derive(Default)]
pub struct List {
    pub entries: Vec<Entry>,
    /// When the next snoozed thread wakes.
    pub next_wake_ms: Option<i64>,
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
                field(from, "environmentId") == Some(environment_id)
                    && field(from, "threadId").is_some_and(|id| live.contains(id))
            });
            model::is_listed(thread)
                && !under_parent
                && (hidden.is_empty() || !hidden.contains(&thread_key("", thread.id())))
        })
        .collect()
}

struct Builder<'a> {
    requests: HashMap<&'a str, model::SubagentRequest>,
    now_ms: i64,
}

impl Builder<'_> {
    fn row(&self, thread: &Row, section: Section) -> ThreadRow {
        let request = self.requests.get(thread.id()).copied();
        ThreadRow {
            id: thread.id().to_owned(),
            title: thread
                .str("title")
                .unwrap_or_default()
                .replace(['\n', '\r'], " "),
            section,
            status: model::row_status(thread, request),
            unread: model::has_unseen_completion(thread),
            woke: model::is_woke(thread, request, self.now_ms),
            goal: thread.get("goal").and_then(|goal| field(goal, "status")) == Some("active"),
            can_archive: model::can_archive(thread),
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

pub fn build(
    snapshot: &ShellSnapshot,
    environment_id: &str,
    settings: &Settings,
    view: &View<'_>,
    now_ms: i64,
    no_project: &str,
) -> List {
    let builder = Builder {
        requests: model::subagent_requests(&snapshot.threads),
        now_ms,
    };
    let visible = visible_threads(&snapshot.threads, environment_id, settings);
    let (mut groups, group_of) = groups(&snapshot.projects, &visible, no_project);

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

    let query = search::fold_query(view.query);
    if !query.is_empty() {
        let mut matches: Vec<(i64, ThreadRow)> = sectioned
            .iter()
            .filter_map(|&(thread, section)| {
                let title = thread.str("title").unwrap_or_default();
                let score = search::score(title, thread.str("branch"), &query)?;
                Some((score, builder.row(thread, section)))
            })
            .collect();
        matches.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| b.1.activity_ms.cmp(&a.1.activity_ms))
        });
        return List {
            entries: matches
                .into_iter()
                .map(|(_, row)| Entry::Thread { row, nested: false })
                .collect(),
            next_wake_ms,
        };
    }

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

    let thread_entry = |row| Entry::Thread { row, nested: false };
    let mut entries: Vec<Entry> = sort_pinned_threads_by_order_key(&pinned, |(input, _)| input)
        .into_iter()
        .map(|&(_, thread)| thread_entry(builder.row(thread, Section::Pinned)))
        .collect();

    groups.sort_by(group_order);
    for mut group in groups {
        let kept = group.pinned && !group.archived;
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
        entries.push(Entry::Project {
            key: group.key,
            title: group.title,
            collapsed,
            hidden,
            dot,
        });
        entries.extend(
            rows.into_iter()
                .map(|row| Entry::Thread { row, nested: true }),
        );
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
                .map(|&(_, thread)| thread_entry(builder.row(thread, Section::Snoozed))),
        );
    }
    List {
        entries,
        next_wake_ms,
    }
}
