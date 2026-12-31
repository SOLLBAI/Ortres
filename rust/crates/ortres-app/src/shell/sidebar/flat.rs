//! The list without project folders (`boringSidebarEnabled` off): pinned and active threads as
//! cards, the Working, Snoozed and Settled shelves and the Recent threads (`Sidebar.tsx`).

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use ortres_client::store::Row;
use ortres_client::thread_sort::{
    ActiveThreadSortInput, resolve_settled_thread_timestamp, sort_active_threads_by_order_key,
    sort_settled_threads, to_sortable_timestamp,
};

use super::list::{Builder, Entry, Kind, Shelf, ThreadRow, View};
use super::model::{self, Section, SubagentRequest};

/// `RECENT_THREAD_LIMIT`
const RECENT: usize = 5;
/// `SETTLED_TAIL_INITIAL_COUNT` and `SETTLED_TAIL_PAGE_COUNT`.
pub const SETTLED_INITIAL: usize = 5;
pub const SETTLED_PAGE: usize = 25;
/// `WORKING_EXIT_GRACE_MS`: a run can end moments before its continuation starts.
const EXIT_GRACE_MS: i64 = 2_000;
/// `STALE_EXIT_MS`: a run that ended this long ago has no continuation to come.
const STALE_EXIT_MS: i64 = 60_000;

#[derive(Default)]
struct Held {
    working: bool,
    deadline: Option<i64>,
    /// What the user did with the thread; a change ends the grace.
    placement: Vec<Option<String>>,
}

/// `createInboxReturnTracker`: which threads read as working, and when they came back.
#[derive(Default)]
pub struct Inbox {
    states: HashMap<String, Held>,
    returns: HashMap<String, i64>,
}

impl Inbox {
    pub fn observe(&mut self, threads: &[Row], now_ms: i64) {
        let requests = model::subagent_requests(threads);
        let mut present = HashSet::new();
        for thread in threads {
            let id = thread.id().to_owned();
            let request = requests.get(thread.id()).copied();
            let actual = model::is_working(thread, request);
            let previous = self.states.get(&id);
            let was_working = previous.is_some_and(|held| held.working);
            let placement: Vec<Option<String>> = if actual || was_working {
                [
                    "archivedAt",
                    "deletedAt",
                    "pinnedAt",
                    "settledOverride",
                    "settledAt",
                    "snoozedAt",
                    "snoozedUntil",
                    "activeOrderKey",
                ]
                .iter()
                .map(|key| thread.str(key).map(str::to_owned))
                .collect()
            } else {
                Vec::new()
            };
            let moved = previous.is_some_and(|held| held.placement != placement);
            let excluded = thread.str("archivedAt").is_some()
                || thread.str("deletedAt").is_some()
                || thread.str("pinnedAt").is_some()
                || thread.str("settledOverride") == Some("settled")
                || model::snoozed_until(thread, request, now_ms).is_some();
            let ended =
                model::latest_run(thread).and_then(|run| to_sortable_timestamp(run.completed_at));
            let stale = ended.is_some_and(|at| at <= now_ms - STALE_EXIT_MS);
            let holds = !actual
                && was_working
                && !model::needs_attention(thread, request)
                && !moved
                && !excluded
                && !stale;
            let deadline = holds.then(|| {
                previous
                    .and_then(|held| held.deadline)
                    .unwrap_or(now_ms + EXIT_GRACE_MS)
            });
            let working = actual || deadline.is_some_and(|at| at > now_ms);
            if was_working && !working {
                self.returns.insert(id.clone(), now_ms);
            }
            present.insert(id.clone());
            self.states.insert(
                id,
                Held {
                    working,
                    deadline: deadline.filter(|_| working),
                    placement,
                },
            );
        }
        self.states.retain(|id, _| present.contains(id));
        self.returns.retain(|id, _| present.contains(id));
    }

    pub fn is_working(&self, id: &str) -> Option<bool> {
        self.states.get(id).map(|held| held.working)
    }

    /// When the next grace runs out.
    pub fn next_deadline(&self) -> Option<i64> {
        self.states.values().filter_map(|held| held.deadline).min()
    }
}

/// What the flat list is built from.
pub struct Input<'a> {
    pub builder: &'a Builder<'a>,
    pub view: &'a View<'a>,
    pub environment_id: &'a str,
    /// Pinned in their order.
    pub pinned: Vec<&'a Row>,
    /// Soonest to wake first.
    pub snoozed: Vec<&'a Row>,
    pub active: Vec<&'a Row>,
    pub settled: Vec<&'a Row>,
    /// Older settled threads the server has not sent, and their projects.
    pub unloaded: u64,
    pub older_projects: Vec<String>,
}

fn thread_entry(row: ThreadRow, kind: Kind) -> Entry {
    Entry::Thread {
        row,
        nested: false,
        kind,
    }
}

fn returned_ms(thread: &Row, inbox: Option<&Inbox>) -> i64 {
    let run = model::latest_run(thread);
    [
        thread.str("createdAt"),
        thread.str("unsettledAt"),
        run.as_ref().and_then(|run| run.requested_at),
        run.as_ref().and_then(|run| run.completed_at),
    ]
    .into_iter()
    .filter_map(to_sortable_timestamp)
    .chain(inbox.and_then(|inbox| inbox.returns.get(thread.id()).copied()))
    .max()
    .unwrap_or(0)
}

pub fn entries(input: Input<'_>) -> Vec<Entry> {
    let Input {
        builder,
        view,
        environment_id,
        pinned,
        snoozed,
        active,
        settled,
        unloaded,
        older_projects,
    } = input;
    let flat = &view.flat;
    let open = |thread: &Row| view.open_thread == Some(thread.id());

    let (mut working, mut active): (Vec<&Row>, Vec<&Row>) =
        active.into_iter().partition(|thread| {
            flat.working_shelf && {
                let request: Option<SubagentRequest> = builder.requests.get(thread.id()).copied();
                flat.inbox
                    .and_then(|inbox| inbox.is_working(thread.id()))
                    .unwrap_or_else(|| model::is_working(thread, request))
            }
        });
    if flat.working_shelf {
        active.sort_by_key(|thread| (Reverse(returned_ms(thread, flat.inbox)), thread.id()));
    } else {
        let keyed: Vec<(ActiveThreadSortInput, &Row)> = active
            .iter()
            .map(|&thread| {
                let owned = |key| thread.str(key).map(str::to_owned);
                let input = ActiveThreadSortInput {
                    id: thread.id().to_owned(),
                    created_at: owned("createdAt").unwrap_or_default(),
                    unsettled_at: owned("unsettledAt"),
                    active_order_key: owned("activeOrderKey"),
                    environment_id: Some(environment_id.to_owned()),
                };
                (input, thread)
            })
            .collect();
        active = sort_active_threads_by_order_key(&keyed, |(input, _)| input)
            .into_iter()
            .map(|&(_, thread)| thread)
            .collect();
    }
    working.sort_by_key(|thread| (Reverse(model::send_ms(thread)), thread.id()));
    let settled: Vec<_> = settled
        .iter()
        .map(|&thread| (model::timestamp_input(thread), thread))
        .collect();
    let settled: Vec<&Row> = sort_settled_threads(&settled, |(input, _)| input)
        .into_iter()
        .map(|&(_, thread)| thread)
        .collect();

    // The threads used last, wherever they normally are.
    let mut recent: Vec<(i64, &Row, Section)> = active
        .iter()
        .chain(&working)
        .map(|&thread| (thread, Section::Active))
        .chain(settled.iter().map(|&thread| (thread, Section::Settled)))
        .map(|(thread, section)| {
            let at = resolve_settled_thread_timestamp(&model::timestamp_input(thread));
            let at = to_sortable_timestamp(at.as_deref()).unwrap_or(0);
            (at, thread, section)
        })
        .collect();
    recent.sort_by_key(|&(at, ..)| Reverse(at));
    recent.truncate(RECENT);
    let taken: HashSet<&str> = recent.iter().map(|(_, thread, _)| thread.id()).collect();
    let is_left = |thread: &&Row| !taken.contains(thread.id());

    let mut entries = Vec::new();
    if !recent.is_empty() {
        entries.push(Entry::Recent {
            count: recent.len(),
        });
        entries.extend(
            recent.iter().map(|&(_, thread, section)| {
                thread_entry(builder.row(thread, section), Kind::Slim)
            }),
        );
    }
    let cards = |rows: &[&Row], section, entries: &mut Vec<Entry>| {
        entries.extend(
            rows.iter()
                .filter(|thread| is_left(thread))
                .map(|thread| thread_entry(builder.row(thread, section), Kind::Card)),
        );
    };
    cards(&pinned, Section::Pinned, &mut entries);
    cards(&active, Section::Active, &mut entries);
    if !working.is_empty() {
        entries.push(Entry::Shelf {
            shelf: Shelf::Working,
            count: working.len(),
            expanded: flat.working_expanded,
        });
        working.retain(|thread| flat.working_expanded || open(thread));
        cards(&working, Section::Active, &mut entries);
    }
    if !snoozed.is_empty() {
        entries.push(Entry::Snoozed {
            count: snoozed.len(),
            expanded: view.snoozed_expanded,
        });
        entries.extend(
            snoozed
                .iter()
                .filter(|thread| view.snoozed_expanded || open(thread))
                .map(|thread| thread_entry(builder.row(thread, Section::Snoozed), Kind::Slim)),
        );
    }
    let total = settled.len() + usize::try_from(unloaded).unwrap_or(0);
    let in_recent = settled.iter().filter(|thread| !is_left(thread)).count();
    if entries.is_empty() && total == 0 {
        return entries;
    }
    entries.push(Entry::Shelf {
        shelf: Shelf::Settled,
        count: total - in_recent,
        expanded: flat.settled_expanded,
    });
    let visible = flat.settled_count.max(SETTLED_INITIAL);
    entries.extend(
        settled
            .iter()
            .enumerate()
            .filter(|(at, thread)| open(thread) || (flat.settled_expanded && *at < visible))
            .filter(|(_, thread)| is_left(thread))
            .map(|(_, thread)| thread_entry(builder.row(thread, Section::Settled), Kind::Slim)),
    );
    let hidden = total.saturating_sub(visible.min(settled.len()));
    if flat.settled_expanded && hidden > 0 {
        entries.push(Entry::More {
            count: hidden.min(SETTLED_PAGE),
            project_ids: older_projects,
        });
    }
    entries
}
