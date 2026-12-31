//! The user's own changes to a team's queue, and why a waiting card stays there (`taskQueue.ts`).

use std::collections::{HashMap, HashSet};

use ortres_shared::team_work::{is_cancel_only_task, same_card_work};
use serde_json::{Value, json};

use super::cards::{card_holders, card_number, is_waiting_in_queue, number_cards};
use super::document::{agent, flag, group, is_deleted, list, manager_id, millis, some_text, text};
use super::edits::set_updated;

/// One change to the queue. A waiting task is named by its id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Add {
        id: String,
        at: String,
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

fn same_work(task: &Value, work: &str) -> bool {
    same_card_work(text(task, "title"), card_number(task, "card"), work)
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

/// `placeInQueue`
fn place(tasks: &mut Vec<Value>, group_id: &str, id: &str, position: usize) {
    let Some(from) = tasks.iter().position(|task| text(task, "id") == id) else {
        return;
    };
    let moved = tasks.remove(from);
    let order: Vec<usize> = (0..tasks.len())
        .filter(|index| waits_in(&tasks[*index], group_id))
        .collect();
    let at = match (order.get(position.max(1) - 1), order.last()) {
        (Some(before), _) => *before,
        (None, Some(last)) => last + 1,
        (None, None) => tasks.len(),
    };
    tasks.insert(at, moved);
}

struct Queue<'a> {
    doc: &'a Value,
    group: &'a str,
    manager: &'a str,
    tasks: Vec<Value>,
}

impl Queue<'_> {
    /// A member of the team that takes work: everyone but the manager.
    fn is_worker(&self, id: &str) -> bool {
        id != self.manager
            && agent(self.doc, id)
                .is_some_and(|agent| some_text(agent, "groupId") == Some(self.group))
    }

    fn in_hand(&self, task: &Value) -> bool {
        text(task, "status") == "running"
            || (text(task, "status") == "queued" && !is_waiting_in_queue(task))
            || list(self.doc, "groupRequests").iter().any(|request| {
                text(request, "status") == "running"
                    && request.get("interrupted").is_some()
                    && some_text(request, "handoffTaskId") == Some(text(task, "id"))
            })
    }

    fn on_card(&self, task: &Value, card: u64) -> bool {
        card_number(task, "card") == Some(card)
            && match task.get("queue") {
                Some(queue) => text(queue, "groupId") == self.group,
                None => {
                    let id = text(task, "agentId");
                    id == self.manager || self.is_worker(id)
                }
            }
    }

    /// Takes tasks off the board. A card that waited for a finished one of them no longer does.
    fn take_off(&mut self, gone: &HashSet<String>) {
        let before = std::mem::take(&mut self.tasks);
        for task in &before {
            if gone.contains(text(task, "id")) {
                continue;
            }
            let mut task = task.clone();
            let waits: Vec<bool> = dependencies(&task, &before)
                .into_iter()
                .map(|met| met.is_none_or(|met| !gone.contains(text(met, "id"))))
                .collect();
            if waits.contains(&false) {
                for key in ["after", "afterIds"] {
                    if let Some(Value::Array(items)) = task["queue"].get_mut(key) {
                        let mut index = 0;
                        items.retain(|_| {
                            index += 1;
                            waits.get(index - 1).copied().unwrap_or(true)
                        });
                    }
                }
            }
            self.tasks.push(task);
        }
    }

    /// A waiting task whose work a member already runs or has finished is left over.
    fn drop_leftovers(&mut self) {
        let settled: Vec<Value> = self
            .tasks
            .iter()
            .filter(|task| {
                !is_waiting_in_queue(task)
                    && matches!(text(task, "status"), "running" | "completed" | "failed")
                    && self.is_worker(text(task, "agentId"))
            })
            .cloned()
            .collect();
        let group = self.group;
        self.tasks.retain(|task| {
            !waits_in(task, group)
                || !settled
                    .iter()
                    .any(|done| same_work(done, text(task, "title")))
        });
    }

    fn add(&mut self, id: &str, at: &str, title: &str, member: Option<&str>, urgent: bool) {
        let key = key_from_title(title);
        let taken = self.tasks.iter().any(|task| {
            if is_waiting_in_queue(task) {
                waits_in(task, self.group)
                    && (same_key(queue_text(task, "key"), &key) || same_work(task, title))
            } else {
                matches!(text(task, "status"), "running" | "queued")
                    && self.is_worker(text(task, "agentId"))
                    && same_work(task, title)
            }
        });
        if taken || is_cancel_only_task(title) {
            return;
        }
        let mut queue = json!({ "groupId": self.group, "key": key });
        match member.filter(|member| self.is_worker(member)) {
            Some(member) => {
                queue["sentByUser"] = json!(true);
                queue["pool"] = json!([member]);
            }
            None => queue["manual"] = json!(true),
        }
        if urgent {
            queue["urgent"] = json!(true);
        }
        self.tasks.push(json!({
            "id": id,
            "agentId": self.manager,
            "title": title,
            "status": "queued",
            "progress": 0,
            "startedAt": at,
            "finishedAt": null,
            "result": "",
            "assignedBy": self.manager,
            "depth": 1,
            "queue": queue,
        }));
        if urgent {
            place(&mut self.tasks, self.group, id, 1);
        }
    }

    fn waiting(&mut self, id: &str) -> Option<&mut Value> {
        let group = self.group;
        self.tasks
            .iter_mut()
            .find(|task| text(task, "id") == id && waits_in(task, group))
    }

    fn edit_queue(&mut self, id: &str, edit: impl FnOnce(&mut serde_json::Map<String, Value>)) {
        if let Some(queue) = self
            .waiting(id)
            .and_then(|task| task.get_mut("queue"))
            .and_then(Value::as_object_mut)
        {
            edit(queue);
        }
    }

    fn remove(&mut self, id: &str) {
        let Some(current) = self.waiting(id).map(|task| task.clone()) else {
            return;
        };
        let rest: Vec<&Value> = self
            .tasks
            .iter()
            .filter(|task| {
                text(task, "id") != id
                    && card_number(&current, "card").is_some_and(|card| self.on_card(task, card))
            })
            .collect();
        // Earlier work stands on its own when it finished; what was taken back goes too.
        let all: Vec<&Value> = std::iter::once(&current)
            .chain(rest.iter().copied())
            .collect();
        let keeps_card = card_holders(&all, Some(self.manager)).iter().any(|task| {
            text(task, "id") != id && (self.in_hand(task) || text(task, "status") == "completed")
        });
        let mut gone: HashSet<String> = rest
            .iter()
            .filter(|task| !keeps_card || flag(task, "returned"))
            .map(|task| text(task, "id").to_owned())
            .collect();
        gone.insert(id.to_owned());
        self.take_off(&gone);
    }

    fn remove_card(&mut self, card: u64) {
        let held: Vec<&Value> = self
            .tasks
            .iter()
            .filter(|task| self.on_card(task, card))
            .collect();
        if card_holders(&held, Some(self.manager))
            .iter()
            .any(|task| self.in_hand(task))
        {
            return;
        }
        let gone = held
            .iter()
            .map(|task| text(task, "id").to_owned())
            .collect();
        self.take_off(&gone);
    }

    fn apply(&mut self, change: &Change) {
        self.drop_leftovers();
        match change {
            Change::Add {
                id,
                at,
                task,
                member,
                urgent,
            } => self.add(id, at, task, member.as_deref(), *urgent),
            Change::Send { task, member } => {
                if !self.is_worker(member) {
                    return;
                }
                self.edit_queue(task, |queue| {
                    queue.shift_remove("manual");
                    queue.insert("pool".into(), json!([member]));
                    queue.insert("next".into(), json!(true));
                    queue.insert("sentByUser".into(), json!(true));
                });
                if self.waiting(task).is_some() {
                    place(&mut self.tasks, self.group, task, 1);
                }
            }
            Change::Assign { task, member } => {
                let member = member.as_ref().filter(|member| self.is_worker(member));
                self.edit_queue(task, |queue| {
                    for key in ["manual", "pool", "exclude", "sentByUser"] {
                        queue.shift_remove(key);
                    }
                    match member {
                        Some(member) => {
                            queue.insert("sentByUser".into(), json!(true));
                            queue.insert("pool".into(), json!([member]));
                        }
                        None => {
                            queue.insert("manual".into(), json!(true));
                        }
                    }
                });
            }
            Change::Urgent { task, urgent } => {
                self.edit_queue(task, |queue| {
                    if *urgent {
                        queue.insert("urgent".into(), json!(true));
                    } else {
                        queue.shift_remove("urgent");
                    }
                });
                if *urgent && self.waiting(task).is_some() {
                    place(&mut self.tasks, self.group, task, 1);
                }
            }
            Change::Reorder { task, position } => {
                if self.waiting(task).is_some() {
                    place(&mut self.tasks, self.group, task, *position);
                }
            }
            Change::Remove { task } => self.remove(task),
            Change::RemoveCard(card) => self.remove_card(*card),
        }
    }
}

/// `editTaskQueue`
pub fn change(doc: &mut Value, group_id: &str, change: &Change) {
    let Some(manager) = group(doc, group_id)
        .filter(|group| !is_deleted(group))
        .and_then(manager_id)
        .map(str::to_owned)
    else {
        return;
    };
    let mut queue = Queue {
        doc,
        group: group_id,
        manager: &manager,
        tasks: list(doc, "tasks").to_vec(),
    };
    queue.apply(change);
    let tasks = queue.tasks;
    if tasks != list(doc, "tasks") {
        doc["tasks"] = Value::Array(tasks);
        number_cards(doc);
        set_updated(doc);
    }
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
