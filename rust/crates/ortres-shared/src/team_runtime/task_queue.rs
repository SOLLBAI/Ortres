//! The team's task queue (`taskQueue.ts`): the manager's changes to it, which free member takes
//! which waiting card, and what the manager reads about it.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use super::stamp::Stamp;
use super::state::{Agent, Queue, Request, State, Task, millis, model_key_of};
use super::text::{at_names, join_parts, same_key};
use super::turn::{CardEdit, NewCard, QueueOp};
use super::words::msg;
use crate::js_text::js_trim;
use crate::team_work::{
    card_holders, card_of_key, card_reference, is_cancel_only_task, same_card_work,
};

/// `TEAM_AUTO_HANDOUT`: whether the queue gives cards out without the manager or the user.
const AUTO_HANDOUT: bool = false;

/// The task a member started last.
pub fn latest_task_of<'a>(tasks: &'a [Task], agent_id: &str) -> Option<&'a Task> {
    tasks
        .iter()
        .filter(|task| task.agent_id == agent_id && !task.waits_in_queue())
        .reduce(|latest, task| {
            if task.started_at >= latest.started_at {
                task
            } else {
                latest
            }
        })
}

/// `to: ["any"]` in a queue call: any free member may take the card.
pub fn is_any_member(name: &str) -> bool {
    let name = js_trim(name);
    ["any", "any member", "anyone"]
        .iter()
        .any(|any| name.eq_ignore_ascii_case(any))
}

fn goes_out_itself(to: Option<&[String]>, exclude: Option<&[String]>) -> bool {
    !to.unwrap_or_default().is_empty() || !exclude.unwrap_or_default().is_empty()
}

/// The member already running this work, if any.
pub fn running_work_owner<'a>(
    tasks: impl IntoIterator<Item = &'a Task>,
    members: &[&'a Agent],
    work: &str,
) -> Option<&'a Agent> {
    tasks
        .into_iter()
        .filter(|task| !task.waits_in_queue() && task.is_open())
        .find_map(|task| {
            let owner = members.iter().find(|member| member.id == task.agent_id)?;
            same_card_work(&task.title, task.card, work).then_some(*owner)
        })
}

fn in_hand(task: &Task) -> bool {
    task.is_open() && !task.waits_in_queue()
}

/// The waiting tasks of a team, in the order they are given out.
pub fn queued_tasks<'a>(
    tasks: &'a [Task],
    group_id: &'a str,
) -> impl Iterator<Item = &'a Task> + Clone {
    tasks
        .iter()
        .filter(move |task| task.waits_in_queue() && task.queue_group() == Some(group_id))
}

/// Moves a waiting task to a place in its team's queue, from 1; past the end is the end.
pub fn place_in_queue(tasks: &mut Vec<Task>, group_id: &str, task_id: &str, position: i64) {
    let Some(from) = tasks.iter().position(|task| task.id == task_id) else {
        return;
    };
    let moved = tasks.remove(from);
    let order: Vec<usize> = tasks
        .iter()
        .enumerate()
        .filter(|(_, task)| task.waits_in_queue() && task.queue_group() == Some(group_id))
        .map(|(index, _)| index)
        .collect();
    let place = usize::try_from(position.max(1) - 1).unwrap_or(usize::MAX);
    let at = order
        .get(place)
        .copied()
        .or_else(|| order.last().map(|last| last + 1))
        .unwrap_or(tasks.len());
    tasks.insert(at, moved);
}

/// `satisfiedDependencies`: the finished tasks that satisfy a queued task's `after`, by key.
fn satisfied<'a>(task: &'a Task, tasks: &'a [Task]) -> HashMap<&'a str, &'a Task> {
    let mut done = HashMap::new();
    let Some(queue) = task.queue.as_ref().filter(|queue| !queue.after.is_empty()) else {
        return done;
    };
    if let Some(ids) = &queue.after_ids {
        for (id, key) in ids.iter().zip(&queue.after) {
            if let Some(other) = tasks
                .iter()
                .find(|other| other.id == *id && other.status == "completed")
            {
                done.insert(key.as_str(), other);
            }
        }
        return done;
    }
    let queued_at = millis(&task.started_at);
    for key in &queue.after {
        let other = tasks.iter().find(|other| {
            other.status == "completed"
                && other
                    .queue
                    .as_ref()
                    .is_some_and(|held| held.group_id == queue.group_id && same_key(&held.key, key))
                && other
                    .finished_at
                    .as_deref()
                    .and_then(millis)
                    .is_some_and(|at| queued_at.is_some_and(|queued| at >= queued))
        });
        if let Some(other) = other {
            done.insert(key.as_str(), other);
        }
    }
    done
}

/// Whether the tasks this one waits for are all done.
pub fn unblocked(task: &Task, tasks: &[Task]) -> bool {
    let done = satisfied(task, tasks);
    task.queue
        .iter()
        .flat_map(|queue| &queue.after)
        .all(|key| done.contains_key(key.as_str()))
}

/// Whether a waiting card is for this member: one it names, or anyone it does not exclude.
pub fn may_take(task: &Task, member_id: &str) -> bool {
    task.queue.as_ref().is_none_or(|queue| {
        !queue.exclude.iter().any(|id| id == member_id)
            && (queue.pool.is_empty() || queue.pool.iter().any(|id| id == member_id))
    })
}

fn sent_by_user(task: &Task) -> bool {
    task.queue.as_ref().is_some_and(|queue| queue.sent_by_user)
}

/// Whether a waiting card goes out only when someone hands it out.
pub fn waits_for_hand(task: &Task) -> bool {
    !sent_by_user(task) && (!AUTO_HANDOUT || task.queue.as_ref().is_some_and(|queue| queue.manual))
}

/// Whether a member's latest team task was stopped and still waits for the user.
pub fn stopped_by_user(state: &State, agent_id: &str) -> bool {
    let Some(latest) = latest_task_of(&state.tasks, agent_id)
        .filter(|task| task.status == "stopped" && !task.returned)
    else {
        return false;
    };
    // A run the manager cancelled, or one that was lost, does not wait for the user.
    state
        .group_requests
        .iter()
        .rfind(|request| request.handoff_task_id.as_deref() == Some(&latest.id))
        .is_none_or(|request| request.stop_requested && request.cancelled_by.is_none())
}

/// Failed runs to start again now that the user changed their member's model.
pub fn requests_to_retry<'a>(
    state: &'a State,
    group_id: &'a str,
    manager_id: &'a str,
) -> Vec<&'a Request> {
    state
        .workers(group_id, manager_id)
        .filter(|agent| !agent.paused_by_user)
        .filter_map(|agent| {
            let running = state
                .group_requests
                .iter()
                .any(|request| request.agent_id == agent.id && request.is_running());
            let request = state.latest_request(&agent.id).filter(|_| !running)?;
            let failed_on = request.failed_on.as_ref()?;
            if request.status != "failed" || *failed_on == model_key_of(agent) {
                return None;
            }
            let task = latest_task_of(&state.tasks, &agent.id)?;
            let card = task.card?;
            let taken_over = state.tasks.iter().any(|other| {
                other.id != task.id
                    && other.card == Some(card)
                    && other.started_at >= task.started_at
                    && state
                        .members(group_id)
                        .any(|member| member.id == other.agent_id)
            });
            (task.status == "failed"
                && request.handoff_task_id.as_deref() == Some(&task.id)
                && !taken_over)
                .then_some(request)
        })
        .collect()
}

/// Which free member takes which waiting task now, as (member, task) ids. `starting` are members
/// whose next run is being started, before its request is in the state.
pub fn queue_dispatch(
    state: &State,
    group_id: &str,
    manager_id: &str,
    handoff_limit: u64,
    starting: &HashSet<String>,
) -> Vec<(String, String)> {
    let retried = requests_to_retry(state, group_id, manager_id);
    let members: Vec<&Agent> = state.workers(group_id, manager_id).collect();
    let mut free: Vec<&Agent> = members
        .iter()
        .copied()
        .filter(|agent| {
            !starting.contains(&agent.id)
                && !agent.paused_by_user
                && !retried.iter().any(|request| request.agent_id == agent.id)
                && !state
                    .group_requests
                    .iter()
                    .any(|request| request.agent_id == agent.id && request.is_running())
        })
        .collect();
    let mut out = Vec::new();
    for task in queued_tasks(&state.tasks, group_id) {
        if waits_for_hand(task)
            || !unblocked(task, &state.tasks)
            || task.depth.unwrap_or(1) > handoff_limit
            || running_work_owner(&state.tasks, &members, &task.title).is_some()
        {
            continue;
        }
        let taker = free.iter().position(|agent| {
            // The user's Send now reaches a member they stopped, or one whose last run failed.
            (sent_by_user(task)
                || (!state.held_after_failure(agent) && !stopped_by_user(state, &agent.id)))
                && may_take(task, &agent.id)
        });
        if let Some(taker) = taker {
            out.push((free.remove(taker).id.clone(), task.id.clone()));
        }
    }
    out
}

/// What an earlier member did on a card taken back to To do, for whoever takes it next.
pub fn work_so_far_text(task: &Task) -> String {
    match js_trim(task.work_so_far.as_deref().unwrap_or_default()) {
        "" => String::new(),
        work => format!("Work so far (by an earlier member):\n{work}"),
    }
}

/// What a member is sent for a queued task: the task, and the results of the tasks it waited for.
pub fn queued_task_text(task: &Task, tasks: &[Task]) -> String {
    let done = satisfied(task, tasks);
    let mut parts = vec![task.title.clone(), work_so_far_text(task)];
    for key in task.queue.iter().flat_map(|queue| &queue.after) {
        let Some(before) = done.get(key.as_str()) else {
            continue;
        };
        let result = js_trim(&before.result);
        if !result.is_empty() {
            let name = before.queue.as_ref().map_or(key, |queue| &queue.key);
            parts.push(format!("Result of \"{name}\":\n{result}"));
        }
    }
    join_parts(parts, "\n\n")
}

/// Marks a waiting task as given to a member, so it leaves the queue.
pub fn take_queued_task(tasks: &mut [Task], task_id: &str, agent_id: &str, at: &str) {
    if let Some(task) = tasks
        .iter_mut()
        .find(|task| task.id == task_id && task.waits_in_queue())
    {
        task.agent_id = agent_id.into();
        task.status = "running".into();
        task.started_at = at.into();
    }
}

/// Whether a member's reply should wake whoever asked (`managerWakes`).
pub fn manager_wakes(state: &State, request_id: &str, manager_id: &str, involvement: &str) -> bool {
    let Some(request) = state.request(request_id) else {
        return true;
    };
    let Some((task, queue)) = state
        .handoff_of(request)
        .and_then(|task| Some((task, task.queue.as_ref()?)))
    else {
        return true;
    };
    if involvement == "high" || task.status == "failed" {
        return true;
    }
    let others_work = state.group_requests.iter().any(|other| {
        other.group_id == request.group_id && other.is_working() && other.agent_id != manager_id
    });
    if !others_work {
        return true;
    }
    if involvement == "low" {
        return false;
    }
    // Balanced: results it asked to check, a queue about to run dry, and a member left idle.
    queue.review
        || queued_tasks(&state.tasks, &request.group_id).count() <= 1
        || left_idle(state, &request.group_id, &request.agent_id)
}

fn left_idle(state: &State, group_id: &str, member_id: &str) -> bool {
    let busy = state
        .group_requests
        .iter()
        .any(|request| request.agent_id == member_id && request.is_running())
        || state
            .tasks
            .iter()
            .any(|task| task.agent_id == member_id && task.status == "running");
    !busy
        && !queued_tasks(&state.tasks, group_id).any(|waiting| {
            !waits_for_hand(waiting)
                && unblocked(waiting, &state.tasks)
                && may_take(waiting, member_id)
        })
}

/// How the queue stands, for the manager's wake turn: how many wait and which are stuck.
pub fn queue_summary(state: &State, group_id: &str, manager_id: &str) -> String {
    let waiting: Vec<&Task> = queued_tasks(&state.tasks, group_id).collect();
    if waiting.is_empty() {
        return String::new();
    }
    let members: Vec<&Agent> = state.workers(group_id, manager_id).collect();
    let key = |task: &Task| {
        task.queue
            .as_ref()
            .map(|queue| queue.key.clone())
            .unwrap_or_default()
    };
    let lines: Vec<String> = waiting
        .iter()
        .enumerate()
        .map(|(index, task)| {
            let mut line = format!("{}. {}", index + 1, key(task));
            let pool = task.queue.iter().flat_map(|queue| &queue.pool);
            let names = at_names(
                pool.filter_map(|id| members.iter().find(|member| member.id == *id))
                    .map(|member| &member.name),
            );
            if !names.is_empty() {
                line += &format!(" for {names}");
            }
            if let Some(owner) = running_work_owner(&state.tasks, &members, &task.title) {
                line += &format!(
                    " (@{} is already doing this work; remove it with team_queue_remove)",
                    owner.name
                );
            }
            if let Some(card) = task.card {
                line += &format!(" = card #{card}");
            }
            if waits_for_hand(task) {
                line += ", waits for you";
            }
            line
        })
        .collect();
    let stuck: Vec<String> = waiting
        .iter()
        .filter(|task| !unblocked(task, &state.tasks))
        .map(|task| key(task))
        .collect();
    let how = if waiting.iter().any(|task| waits_for_hand(task)) {
        "A card that waits for you goes out only when you hand it out: one team_send with `tasks: [{ card: N, to: name }]`, one card per free member. The others are already on their way; don't hand those out yourself."
    } else {
        "Queued work is given out automatically; don't hand it out yourself."
    };
    let blocked = if stuck.is_empty() {
        String::new()
    } else {
        format!("Waiting on tasks that are not done: {}.", stuck.join(", "))
    };
    join_parts(
        [
            &format!(
                "Queue: {} task(s) waiting, in order ({}).",
                waiting.len(),
                lines.join("; ")
            ),
            how,
            &blocked,
        ],
        " ",
    )
}

/// Who changes the queue, and from where.
pub struct QueueChange<'a> {
    pub group_id: &'a str,
    pub manager_id: &'a str,
    /// The task the manager was working on, so replies to queued tasks go up its chain.
    pub parent_task_id: Option<&'a str>,
    pub depth: u64,
    /// The team's hand-off limit; new work past it is refused like a deep hand-off.
    pub handoff_limit: Option<u64>,
    /// Tasks whose runs were stopped: not work in progress.
    pub stopped_task_ids: HashSet<String>,
    /// The user made these changes on the board, not the manager with its tools.
    pub by_user: bool,
}

#[derive(Debug, Default)]
pub struct QueueChanged {
    /// What could not be done, as lines for the chat.
    pub notes: Vec<String>,
    /// Cards that got another number than the manager was told, because someone took it meanwhile.
    pub renumbered: HashMap<u64, u64>,
}

pub fn too_deep_note(limit: u64) -> String {
    msg(
        "Stopped handing out: this request already went through {count} hand-offs. Reply in the chat to continue.",
        &[("count", json!(limit))],
    )
}

/// `applyQueueOps`: applies the queue changes to the team's tasks. Names that match no member and
/// keys that match no waiting task come back as notes, not guessed at.
pub fn apply_queue_ops(
    state: &mut State,
    change: &QueueChange,
    ops: &[QueueOp],
    stamp: &mut Stamp,
) -> QueueChanged {
    let mut tasks = std::mem::take(&mut state.tasks);
    let mut board = Board {
        state,
        change,
        ops,
        members: state.workers(change.group_id, change.manager_id).collect(),
        waiting_runs: state
            .group_requests
            .iter()
            .filter(|request| request.is_running() && request.interrupted.is_some())
            .filter_map(|request| request.handoff_task_id.as_deref())
            .collect(),
        tasks: &mut tasks,
        done: QueueChanged::default(),
        resolve_after: HashSet::new(),
        placed_on_top: 0,
    };
    let too_deep = change
        .handoff_limit
        .filter(|limit| change.depth > *limit)
        .filter(|_| ops.iter().any(|op| matches!(op, QueueOp::Add(_))));
    if let Some(limit) = too_deep {
        board.done.notes.push(too_deep_note(limit));
    }
    board.drop_leftovers();
    for op in ops {
        match op {
            QueueOp::Done => {}
            QueueOp::Unreadable { tool } => board.note(
                "A {tool} call was too large to read, so the queue did not change. Queue fewer tasks per call.",
                &[("tool", json!(tool))],
            ),
            QueueOp::Add(card) => {
                if too_deep.is_none() {
                    board.add(card, stamp);
                }
            }
            QueueOp::Remove { key } => board.remove(key),
            QueueOp::Reorder {
                key,
                before,
                position,
            } => board.reorder(key, before.as_deref(), *position),
            QueueOp::Send { key, to } => board.send(key, to),
            QueueOp::Edit(edit) => board.edit(edit),
        }
    }
    board.pin_after();
    let done = board.done;
    state.tasks = tasks;
    done
}

struct Board<'a> {
    state: &'a State,
    change: &'a QueueChange<'a>,
    ops: &'a [QueueOp],
    members: Vec<&'a Agent>,
    /// Runs that wait for the user's Continue: their tasks read as stopped, yet a member has them.
    waiting_runs: HashSet<&'a str>,
    tasks: &'a mut Vec<Task>,
    done: QueueChanged,
    /// Tasks added or re-keyed by this call whose `after` keys must be pinned to task ids.
    resolve_after: HashSet<String>,
    /// Cards this call puts on top keep the order it names them in.
    placed_on_top: i64,
}

impl Board<'_> {
    fn note(&mut self, source: &str, values: &[(&str, Value)]) {
        self.done.notes.push(msg(source, values));
    }

    fn not_waiting(&mut self, key: &str) {
        self.note(
            "No task called {key} is waiting in the queue.",
            &[("key", json!(key))],
        );
    }

    fn ids_of(&mut self, names: Option<&[String]>) -> Option<Vec<String>> {
        let mut ids = Vec::new();
        for name in names? {
            match self
                .members
                .iter()
                .find(|member| same_key(&member.name, name))
            {
                Some(member) => ids.push(member.id.clone()),
                None => self.note(
                    "The queue has no member named @{name}.",
                    &[("name", json!(name))],
                ),
            }
        }
        Some(ids)
    }

    fn pool_of(&mut self, to: Option<&Vec<String>>) -> Option<Vec<String>> {
        let named: Option<Vec<String>> = to.map(|to| {
            to.iter()
                .filter(|name| !is_any_member(name))
                .cloned()
                .collect()
        });
        self.ids_of(named.as_deref())
    }

    fn in_hand(&self, task: &Task) -> bool {
        in_hand(task) || self.waiting_runs.contains(task.id.as_str())
    }

    fn on_card(&self, task: &Task, card: u64) -> bool {
        task.card == Some(card)
            && match task.queue_group() {
                Some(group) => group == self.change.group_id,
                None => {
                    task.agent_id == self.change.manager_id
                        || self.members.iter().any(|member| member.id == task.agent_id)
                }
            }
    }

    fn waits_here(&self, task: &Task) -> bool {
        task.waits_in_queue() && task.queue_group() == Some(self.change.group_id)
    }

    fn waiting(&self, key: &str) -> Option<usize> {
        let card = card_of_key(key).map(|named| {
            let new = self.done.renumbered.get(&named);
            new.copied().unwrap_or(named)
        });
        self.tasks.iter().position(|task| {
            self.waits_here(task)
                && match card {
                    Some(card) => task.card == Some(card),
                    None => task
                        .queue
                        .as_ref()
                        .is_some_and(|queue| same_key(&queue.key, key)),
                }
        })
    }

    /// Takes tasks off the board; a card that waited for finished ones among them no longer does.
    fn take_off(&mut self, gone: &HashSet<String>) {
        let before = self.tasks.clone();
        self.tasks.retain(|task| !gone.contains(&task.id));
        for task in self.tasks.iter_mut() {
            let met = satisfied(task, &before);
            let Some(queue) = &task.queue else { continue };
            let waits: Vec<bool> = queue
                .after
                .iter()
                .map(|key| {
                    !met.get(key.as_str())
                        .is_some_and(|done| gone.contains(&done.id))
                })
                .collect();
            if waits.iter().all(|waits| *waits) {
                continue;
            }
            let left = |list: &[String]| -> Vec<String> {
                list.iter()
                    .zip(&waits)
                    .filter(|(_, waits)| **waits)
                    .map(|(item, _)| item.clone())
                    .collect()
            };
            let (after, after_ids) = (left(&queue.after), queue.after_ids.as_deref().map(left));
            if let Some(queue) = &mut task.queue {
                queue.after = after;
                queue.after_ids = after_ids;
            }
        }
    }

    fn put_on_top(&mut self, id: &str) {
        self.placed_on_top += 1;
        place_in_queue(self.tasks, self.change.group_id, id, self.placed_on_top);
    }

    /// Drops waiting cards whose work a member already runs or has finished elsewhere.
    fn drop_leftovers(&mut self) {
        let settled: Vec<(String, Option<u64>)> = self
            .tasks
            .iter()
            .filter(|task| {
                !task.waits_in_queue()
                    && matches!(task.status.as_str(), "running" | "completed" | "failed")
                    && self.members.iter().any(|member| member.id == task.agent_id)
            })
            .map(|task| (task.title.clone(), task.card))
            .collect();
        let stale: Vec<(String, String)> = self
            .tasks
            .iter()
            .filter(|task| {
                self.waits_here(task)
                    && settled
                        .iter()
                        .any(|(title, card)| same_card_work(title, *card, &task.title))
            })
            .filter_map(|task| Some((task.id.clone(), task.queue.as_ref()?.key.clone())))
            .collect();
        for (id, key) in stale {
            self.tasks.retain(|task| task.id != id);
            self.note(
                "Dropped {key} from the queue: that work is already running or done.",
                &[("key", json!(key))],
            );
        }
    }

    /// The number a new card gets, when the server told one and nothing took it meanwhile.
    fn card_for(&mut self, new: &NewCard) -> Option<u64> {
        let card = new.card?;
        let own = |other: &&super::state::Card| other.group_id == self.change.group_id;
        let taken = |number: u64| {
            self.state
                .cards
                .iter()
                .filter(own)
                .any(|other| other.number == number)
                || self.tasks.iter().any(|task| self.on_card(task, number))
        };
        if card_reference(&new.task).is_some_and(taken) {
            return None;
        }
        if !taken(card) {
            return Some(card);
        }
        let used = self.state.cards.iter().filter(own).map(|card| card.number);
        let on_board = self
            .tasks
            .iter()
            .filter_map(|task| task.card.filter(|card| self.on_card(task, *card)));
        let told = self.ops.iter().filter_map(|op| match op {
            QueueOp::Add(new) => new.card,
            _ => None,
        });
        let number = used.chain(on_board).chain(told).max().unwrap_or(card) + 1;
        self.done.renumbered.insert(card, number);
        Some(number)
    }

    fn add(&mut self, new: &NewCard, stamp: &mut Stamp) {
        let key = [("key", json!(new.key))];
        if is_cancel_only_task(&new.task) {
            return self.note(
                "Not queued: {key} only cancels work. Use team_cancel to stop a run, or team_queue_remove to drop a waiting entry.",
                &key,
            );
        }
        if self.waiting(&new.key).is_some() {
            return self.note("The queue already has a task called {key}.", &key);
        }
        let stopped = &self.change.stopped_task_ids;
        let live = self.tasks.iter().filter(|task| !stopped.contains(&task.id));
        let owner = running_work_owner(live, &self.members, &new.task).map(|owner| &owner.name);
        if let Some(name) = owner {
            let name = json!(name);
            return self.note(
                "Not queued: @{name} is already working on {key}. One member per task.",
                &[("name", name), ("key", json!(new.key))],
            );
        }
        let twin = self
            .tasks
            .iter()
            .filter(|task| self.waits_here(task))
            .find(|task| same_card_work(&task.title, task.card, &new.task))
            .and_then(|task| task.queue.as_ref())
            .map(|queue| queue.key.clone());
        if let Some(other) = twin {
            return self.note(
                "Not queued: {key} is the same work as {other}, which is already waiting.",
                &[("key", json!(new.key)), ("other", json!(other))],
            );
        }
        let pool = self.pool_of(new.to.as_ref()).unwrap_or_default();
        let exclude = self.ids_of(new.exclude.as_deref()).unwrap_or_default();
        let id = stamp.id();
        let card = self.card_for(new);
        self.resolve_after.insert(id.clone());
        self.tasks.push(Task {
            id: id.clone(),
            // The manager holds it until a member takes it, so it counts as the team's work.
            agent_id: self.change.manager_id.into(),
            title: new.task.clone(),
            status: "queued".into(),
            progress: json!(0),
            started_at: stamp.at.into(),
            assigned_by: Some(self.change.manager_id.into()),
            depth: Some(self.change.depth),
            card,
            parent_task_id: self.change.parent_task_id.map(str::to_owned),
            worktree: new.worktree,
            queue: Some(Queue {
                group_id: self.change.group_id.into(),
                key: new.key.clone(),
                manual: !goes_out_itself(new.to.as_deref(), new.exclude.as_deref()),
                sent_by_user: self.change.by_user && !pool.is_empty(),
                pool,
                exclude,
                after: new.after.clone().unwrap_or_default(),
                urgent: new.urgent == Some(true),
                review: new.review == Some(true),
                ..Queue::default()
            }),
            ..Task::default()
        });
        if new.urgent == Some(true) {
            self.put_on_top(&id);
        }
    }

    fn remove(&mut self, key: &str) {
        let manager = Some(self.change.manager_id);
        let Some(index) = self.waiting(key) else {
            let card = card_of_key(key).or_else(|| {
                let named = self.tasks.iter().rfind(|task| {
                    task.queue.as_ref().is_some_and(|queue| {
                        queue.group_id == self.change.group_id && same_key(&queue.key, key)
                    })
                });
                named?.card
            });
            let Some(card) = card else {
                return self.not_waiting(key);
            };
            let held: Vec<&Task> = self
                .tasks
                .iter()
                .filter(|task| self.on_card(task, card))
                .collect();
            if card_holders(&held, manager)
                .iter()
                .any(|task| self.in_hand(task))
            {
                return self.note(
                    "Not removed: a member is still working on card #{card}.",
                    &[("card", json!(card))],
                );
            }
            if held.is_empty() {
                return self.not_waiting(key);
            }
            let gone = held.iter().map(|task| task.id.clone()).collect();
            return self.take_off(&gone);
        };
        let current = &self.tasks[index];
        let rest: Vec<&Task> = self
            .tasks
            .iter()
            .filter(|task| {
                task.id != current.id && current.card.is_some_and(|card| self.on_card(task, card))
            })
            .collect();
        let mut held = vec![current];
        held.extend(&rest);
        // Earlier work stands on its own when it finished; what was taken back leaves with the card.
        let keeps_card = card_holders(&held, manager).iter().any(|task| {
            task.id != current.id && (self.in_hand(task) || task.status == "completed")
        });
        let mut gone = HashSet::from([current.id.clone()]);
        gone.extend(
            rest.iter()
                .filter(|task| !keeps_card || task.returned)
                .map(|task| task.id.clone()),
        );
        self.take_off(&gone);
    }

    fn reorder(&mut self, key: &str, before: Option<&str>, position: Option<i64>) {
        let Some(index) = self.waiting(key) else {
            return self.not_waiting(key);
        };
        let id = self.tasks[index].id.clone();
        let order: Vec<&str> = queued_tasks(self.tasks, self.change.group_id)
            .map(|task| task.id.as_str())
            .filter(|other| *other != id)
            .collect();
        let position = match before {
            None => position.or_else(|| i64::try_from(order.len() + 1).ok()),
            Some(before) => {
                let Some(index) = self.waiting(before) else {
                    return self.not_waiting(before);
                };
                let before = self.tasks[index].id.as_str();
                // Before itself: it already stands there.
                order
                    .iter()
                    .position(|other| *other == before)
                    .and_then(|at| i64::try_from(at + 1).ok())
            }
        };
        if let Some(position) = position.filter(|position| *position > 0) {
            place_in_queue(self.tasks, self.change.group_id, &id, position);
        }
    }

    fn send(&mut self, key: &str, to: &str) {
        let Some(index) = self.waiting(key) else {
            return self.not_waiting(key);
        };
        let Some(member) = self
            .ids_of(Some(&[to.to_owned()]))
            .and_then(|ids| ids.into_iter().next())
        else {
            return;
        };
        let id = self.tasks[index].id.clone();
        if let Some(queue) = &mut self.tasks[index].queue {
            queue.manual = false;
            queue.pool = vec![member];
            queue.next = true;
            queue.sent_by_user |= self.change.by_user;
        }
        self.put_on_top(&id);
    }

    fn edit(&mut self, edit: &CardEdit) {
        let Some(index) = self.waiting(&edit.key) else {
            return self.not_waiting(&edit.key);
        };
        let pool = self.pool_of(edit.to.as_ref());
        let exclude = self.ids_of(edit.exclude.as_deref());
        let by_user = self.change.by_user;
        let id = self.tasks[index].id.clone();
        let task = &mut self.tasks[index];
        if let Some(title) = &edit.task {
            task.title.clone_from(title);
        }
        let Some(queue) = &mut task.queue else {
            return;
        };
        // A new `to` decides again whether the queue hands it out by itself: `[]` makes it manual.
        queue.manual = match &edit.to {
            None => queue.manual && edit.exclude.as_ref().is_none_or(Vec::is_empty),
            to => {
                let exclude = edit.exclude.as_deref().unwrap_or(&queue.exclude);
                !goes_out_itself(to.as_deref(), Some(exclude))
            }
        };
        if let Some(pool) = pool {
            queue.pool = pool;
        }
        let sent = if edit.to.is_none() {
            queue.sent_by_user
        } else {
            by_user
        };
        queue.sent_by_user = sent && !queue.pool.is_empty();
        if let Some(exclude) = exclude {
            queue.exclude = exclude;
        }
        queue.after_ids = None;
        if let Some(after) = &edit.after {
            queue.after.clone_from(after);
        }
        queue.urgent = edit.urgent.unwrap_or(queue.urgent);
        queue.review = edit.review.unwrap_or(queue.review);
        if edit.after.is_some() {
            self.resolve_after.insert(id.clone());
        }
        if edit.urgent == Some(true) {
            self.put_on_top(&id);
        }
    }

    /// Pins `after` keys to the waiting tasks they name. When one cannot be pinned the keys stay as
    /// they are, so a missing key never runs early.
    fn pin_after(&mut self) {
        for index in 0..self.tasks.len() {
            let task = &self.tasks[index];
            let Some(queue) = task
                .queue
                .as_ref()
                .filter(|queue| !queue.after.is_empty() && self.resolve_after.contains(&task.id))
            else {
                continue;
            };
            let ids: Option<Vec<String>> = queue
                .after
                .iter()
                .map(|key| {
                    let other = self.tasks.iter().find(|other| {
                        other.id != task.id
                            && other.waits_in_queue()
                            && other.queue.as_ref().is_some_and(|held| {
                                held.group_id == queue.group_id && same_key(&held.key, key)
                            })
                    });
                    other.map(|other| other.id.clone())
                })
                .collect();
            if let (Some(ids), Some(queue)) = (ids, &mut self.tasks[index].queue) {
                queue.after_ids = Some(ids);
            }
        }
    }
}
