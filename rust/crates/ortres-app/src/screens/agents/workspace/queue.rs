//! The user's own changes to a team's queue, and why a waiting card stays there (`taskQueue.ts`).

use std::collections::{HashMap, HashSet};

use ortres_shared::team_runtime::turn::{CardEdit, NewCard, QueueOp};
use serde_json::Value;

use super::cards::{card_number, is_waiting_in_queue};
use super::document::{agent, flag, list, millis, some_text, text};

/// One change to the queue. A waiting task is named by its id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Add {
        task: String,
        /// The member it is for; nobody leaves it to the manager.
        member: Option<String>,
        urgent: bool,
    },
    Send {
        task: String,
        member: String,
    },
    Assign {
        task: String,
        member: Option<String>,
    },
    Urgent {
        task: String,
        urgent: bool,
    },
    /// Its place in the queue, from 1; past the end is the end.
    Reorder {
        task: String,
        position: usize,
    },
    Remove {
        task: String,
    },
    /// A card that no longer waits.
    RemoveCard(u64),
}

/// `queueKeyFromTitle`
fn key_from_title(title: &str) -> String {
    let mut slug = String::new();
    for letter in title.to_lowercase().chars() {
        if letter.is_ascii_alphanumeric() {
            slug.push(letter);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug: String = slug.trim_end_matches('-').chars().take(80).collect();
    if slug.is_empty() { "task".into() } else { slug }
}

fn same_key(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

fn queue_text<'a>(task: &'a Value, key: &str) -> &'a str {
    task.get("queue").map_or("", |queue| text(queue, key))
}

fn queue_list<'a>(task: &'a Value, key: &str) -> Vec<&'a str> {
    task.get("queue")
        .map(|queue| list(queue, key))
        .unwrap_or_default()
        .iter()
        .filter_map(Value::as_str)
        .collect()
}

fn waits_in(task: &Value, group_id: &str) -> bool {
    is_waiting_in_queue(task) && queue_text(task, "groupId") == group_id
}

/// `satisfiedDependencies`: for each task that this one waits for, the finished one.
fn dependencies<'a>(task: &Value, tasks: &'a [Value]) -> Vec<Option<&'a Value>> {
    let after = queue_list(task, "after");
    let pinned = task
        .get("queue")
        .is_some_and(|queue| queue.get("afterIds").is_some());
    let done = |other: &&Value| text(other, "status") == "completed";
    if pinned {
        let ids = queue_list(task, "afterIds");
        return (0..after.len())
            .map(|index| {
                let id = ids.get(index)?;
                tasks
                    .iter()
                    .find(|other| text(other, "id") == *id && done(other))
            })
            .collect();
    }
    let queued_at = millis(text(task, "startedAt"));
    after
        .iter()
        .map(|key| {
            tasks.iter().find(|other| {
                queue_text(other, "groupId") == queue_text(task, "groupId")
                    && some_text(other.get("queue").unwrap_or(&Value::Null), "key")
                        .is_some_and(|other| same_key(other, key))
                    && done(other)
                    && some_text(other, "finishedAt").and_then(millis) >= queued_at
                    && queued_at.is_some()
            })
        })
        .collect()
}

/// The change as the teams' rules take it: they name a waiting card by its key and a member by its
/// name.
pub fn op(doc: &Value, change: &Change) -> Option<QueueOp> {
    let key = |id: &str| {
        let task = list(doc, "tasks")
            .iter()
            .find(|task| text(task, "id") == id)?;
        some_text(&task["queue"], "key").map(str::to_owned)
    };
    let name = |id: &str| agent(doc, id).map(|agent| text(agent, "name").to_owned());
    let to = |member: &Option<String>| member.as_deref().and_then(name).map(|name| vec![name]);
    Some(match change {
        Change::Add {
            task,
            member,
            urgent,
        } => QueueOp::Add(NewCard {
            key: key_from_title(task),
            task: task.clone(),
            to: to(member),
            urgent: urgent.then_some(true),
            ..NewCard::default()
        }),
        Change::Send { task, member } => QueueOp::Send {
            key: key(task)?,
            to: name(member)?,
        },
        Change::Assign { task, member } => QueueOp::Edit(CardEdit {
            key: key(task)?,
            to: Some(to(member).unwrap_or_default()),
            exclude: Some(Vec::new()),
            ..CardEdit::default()
        }),
        Change::Urgent { task, urgent } => QueueOp::Edit(CardEdit {
            key: key(task)?,
            urgent: Some(*urgent),
            ..CardEdit::default()
        }),
        Change::Reorder { task, position } => QueueOp::Reorder {
            key: key(task)?,
            before: None,
            position: i64::try_from(*position).ok(),
        },
        Change::Remove { task } => QueueOp::Remove { key: key(task)? },
        Change::RemoveCard(card) => QueueOp::Remove {
            key: format!("card #{card}"),
        },
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wait {
    /// Cards that must finish first.
    After(Vec<String>),
    Busy(Vec<String>),
    Paused(Vec<String>),
}

/// `queueWaits`: what keeps each waiting card from going out, by task. A card that the manager
/// hands out has no reason.
pub fn waits(doc: &Value, group_id: &str) -> HashMap<String, Wait> {
    let tasks = list(doc, "tasks");
    let working: HashSet<&str> = list(doc, "groupRequests")
        .iter()
        .chain(tasks)
        .filter(|item| text(item, "status") == "running")
        .map(|item| text(item, "agentId"))
        .collect();
    let mut waits = HashMap::new();
    for task in tasks.iter().filter(|task| waits_in(task, group_id)) {
        let id = text(task, "id").to_owned();
        let (after, pinned) = (queue_list(task, "after"), queue_list(task, "afterIds"));
        let open: Vec<String> = dependencies(task, tasks)
            .iter()
            .enumerate()
            .filter(|(_, met)| met.is_none())
            .map(|(index, _)| {
                let key = after.get(index).copied().unwrap_or_default();
                tasks
                    .iter()
                    .find(|other| match pinned.get(index) {
                        Some(id) => text(other, "id") == *id,
                        None => {
                            queue_text(other, "groupId") == group_id
                                && same_key(queue_text(other, "key"), key)
                        }
                    })
                    .and_then(|other| card_number(other, "card"))
                    .map_or_else(|| key.to_owned(), |card| format!("#{card}"))
            })
            .collect();
        if !open.is_empty() {
            waits.insert(id, Wait::After(open));
            continue;
        }
        if !task
            .get("queue")
            .is_some_and(|queue| flag(queue, "sentByUser"))
        {
            continue;
        }
        let pool = queue_list(task, "pool");
        let pool: Vec<&Value> = list(doc, "agents")
            .iter()
            .filter(|agent| pool.contains(&text(agent, "id")))
            .collect();
        let paused = |agent: &&Value| flag(agent, "pausedByUser");
        let busy = |agent: &&Value| working.contains(text(agent, "id"));
        if pool.is_empty() || pool.iter().any(|agent| !paused(agent) && !busy(agent)) {
            continue;
        }
        let names = pool.iter().map(|agent| text(agent, "name").to_owned());
        let names = names.collect();
        waits.insert(
            id,
            if pool.iter().all(paused) {
                Wait::Paused(names)
            } else {
                Wait::Busy(names)
            },
        );
    }
    waits
}
