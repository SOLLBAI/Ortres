//! Ending a member's run (`teamCancel.ts`) and taking its card back to To do (`teamReturn.ts`).

use std::collections::{HashMap, HashSet};

use serde_json::json;

use super::requests::may_retry;
use super::stamp::Stamp;
use super::state::{CancelledBy, Queue, Request, Returning, State, Task};
use super::task_cards::{board_tasks, card_text};
use super::task_queue::{is_any_member, place_in_queue, queued_tasks};
use super::text::plain_name;
use super::turn::{Cancel, Return};
use super::words::msg;
use crate::team_work::card_holders;

/// The reason a member's run shows when the user took its card back.
pub const CARD_RETURNED_REASON: &str = "The user took this card back to To do.";

/// `applyTeamCancels`: marks the runs a manager cancelled when its turn ended. Returns the ids of
/// the requests; the ones already held only need settling.
pub fn apply_cancels(
    state: &mut State,
    group_id: &str,
    manager_id: &str,
    cancels: &[Cancel],
    stamp: &mut Stamp,
) -> Vec<String> {
    let manages = state
        .group(group_id)
        .is_some_and(|group| group.is_manager(manager_id));
    let Some(manager) = state
        .agent(manager_id)
        .filter(|_| manages)
        .map(|agent| agent.name.clone())
    else {
        return Vec::new();
    };
    let mut reasons: HashMap<String, (&str, bool)> = HashMap::new();
    for cancel in cancels {
        for name in &cancel.members {
            let member = state
                .workers(group_id, manager_id)
                .find(|agent| plain_name(&agent.name) == plain_name(name));
            if let Some(member) = member {
                reasons
                    .entry(member.id.clone())
                    .or_insert((&cancel.reason, cancel.quiet));
            }
        }
    }
    let mut stopped = Vec::new();
    let mut told: Vec<String> = Vec::new();
    let mut tasks: HashSet<String> = HashSet::new();
    for request in &mut state.group_requests {
        let Some((reason, quiet)) = reasons.get(&request.agent_id) else {
            continue;
        };
        if request.group_id != group_id || !request.is_running() || request.stop_requested {
            continue;
        }
        request.stop_requested = true;
        request.cancelled_by = Some(CancelledBy {
            agent_id: manager_id.into(),
            reason: (*reason).into(),
        });
        stopped.push(request.id.clone());
        tasks.extend(request.handoff_task_id.clone());
        if !quiet && !told.contains(&request.agent_id) {
            told.push(request.agent_id.clone());
        }
    }
    for agent_id in told {
        let name = state.agent(&agent_id).map(|agent| agent.name.clone());
        let reason = reasons.get(&agent_id).map_or("", |(reason, _)| reason);
        let mut values = vec![("manager", json!(manager)), ("name", json!(name))];
        let text = if reason.is_empty() {
            msg("@{manager} cancelled @{name}'s run.", &values)
        } else {
            values.push(("reason", json!(reason)));
            msg("@{manager} cancelled @{name}'s run: {reason}", &values)
        };
        let note = stamp.note(text);
        state.log_mut(group_id).push(note);
    }
    for task in &mut state.tasks {
        if tasks.contains(&task.id) {
            task.cancelled = true;
        }
    }
    stopped
}

/// The member task that holds a team's card now: the one running, else the one the board shows.
fn holder_of<'a>(state: &'a State, group_id: &str, card: u64) -> Option<&'a Task> {
    let mut on_card: Vec<&Task> = state
        .tasks
        .iter()
        .filter(|task| {
            task.card == Some(card)
                && !task.waits_in_queue()
                && state
                    .members(group_id)
                    .any(|agent| agent.id == task.agent_id)
        })
        .collect();
    on_card.sort_by_key(|task| task.started_at.as_str());
    let manager = state
        .group(group_id)
        .and_then(|group| group.deputy_id.as_deref());
    let held = card_holders(&on_card, manager);
    held.iter()
        .rfind(|task| task.status == "running")
        .copied()
        .or_else(|| board_tasks(&held).last().copied())
        .or_else(|| held.last().copied())
}

/// Takes back the cards whose run the user stopped and whose member has been given another card
/// since: Retry only reaches a member's newest run, so nobody would go on with them.
pub fn return_left_cards(state: &mut State) {
    let left: HashSet<String> = state
        .group_requests
        .iter()
        .enumerate()
        .filter(|(_, request)| {
            request.status == "stopped"
                && request.stop_requested
                && request.cancelled_by.is_none()
                && may_retry(state, request)
        })
        .filter_map(|(index, request)| {
            let task = state.handoff_of(request)?;
            let card = task.card?;
            let moved_on = |later: &Request| {
                later.agent_id == request.agent_id
                    && state
                        .handoff_of(later)
                        .is_some_and(|other| other.card.is_some_and(|other| other != card))
            };
            let left = state.group_requests[index + 1..].iter().any(moved_on)
                && !gone_on(state, task, card);
            left.then(|| task.id.clone())
        })
        .collect();
    for task in &mut state.tasks {
        if left.contains(&task.id) && task.returning.is_none() {
            task.returning = Some(Returning {
                manual: true,
                ..Returning::default()
            });
        }
    }
}

/// Whether the card of a stopped task has a newer run, or waits in To do.
fn gone_on(state: &State, task: &Task, card: u64) -> bool {
    let group_of = |task: &Task| {
        state
            .agent(&task.agent_id)
            .and_then(|agent| agent.group_id.clone())
    };
    let group = group_of(task);
    state.tasks.iter().any(|other| {
        other.id != task.id
            && other.card == Some(card)
            && other.assigned_by.is_some()
            && (other.is_open() || other.started_at >= task.started_at)
            && group_of(other) == group
    })
}

/// `arriveReturnedCards`: puts every card whose taken-back run has really ended into To do. Runs on
/// every change, in every client: the waiting card's id comes from the task it replaces.
pub fn arrive_returned_cards(state: &mut State) {
    let mut ended = Vec::new();
    for task in &mut state.tasks {
        if task.returning.is_none() || task.is_open() {
            continue;
        }
        let returning = task.returning.take();
        if task.status == "completed" {
            continue;
        }
        task.returned = true;
        task.status = "stopped".into();
        ended.extend(returning.map(|returning| (task.clone(), returning)));
    }
    for (holder, returning) in ended {
        let group = state
            .agent(&holder.agent_id)
            .and_then(|agent| state.group(agent.group_id.as_deref()?));
        let Some((group_id, manager_id)) =
            group.and_then(|group| Some((group.id.clone(), group.deputy_id.clone()?)))
        else {
            continue;
        };
        let id = format!("{}:todo", holder.id);
        if state.tasks.iter().any(|task| task.id == id) {
            continue;
        }
        let waiting: Vec<&str> = queued_tasks(&state.tasks, &group_id)
            .filter_map(|task| task.queue.as_ref())
            .map(|queue| queue.key.as_str())
            .collect();
        let key = holder
            .queue
            .as_ref()
            .map(|queue| queue.key.clone())
            .filter(|key| !waiting.contains(&key.as_str()))
            .unwrap_or_else(|| match holder.card {
                Some(card) => format!("card-{card}"),
                None => format!("card-{}", holder.id),
            });
        let end = i64::try_from(waiting.len() + 1).unwrap_or(i64::MAX);
        state.tasks.push(Task {
            id: id.clone(),
            agent_id: manager_id.clone(),
            title: returning.task.unwrap_or_else(|| card_text(&holder)),
            status: "queued".into(),
            progress: json!(0),
            started_at: holder.finished_at.unwrap_or(holder.started_at),
            assigned_by: Some(manager_id),
            supersedes: Some(holder.id),
            card: holder.card,
            card_parent: holder.card_parent,
            depth: holder.depth,
            parent_task_id: holder.parent_task_id,
            worktree: holder.worktree,
            work_so_far: holder.work_so_far,
            queue: Some(Queue {
                group_id: group_id.clone(),
                key,
                manual: returning.manual,
                pool: returning.pool.unwrap_or_default(),
                review: holder.queue.is_some_and(|queue| queue.review),
                ..Queue::default()
            }),
            ..Task::default()
        });
        let place = returning.position.unwrap_or(end);
        place_in_queue(&mut state.tasks, &group_id, &id, place);
    }
}

/// `returnTeamCards`: takes board cards back to To do. A member still running on a card is stopped
/// like `team_cancel`, with the cancels this returns. `by` is who took them back, or `None` for the
/// user.
pub fn return_cards(
    state: &mut State,
    group_id: &str,
    returns: &[Return],
    by: Option<&str>,
    stamp: &mut Stamp,
) -> Vec<Cancel> {
    let mut cancels = Vec::new();
    let mut returned: HashMap<String, (Returning, bool)> = HashMap::new();
    let mut notes = Vec::new();
    for entry in returns {
        let pool: Vec<String> = state
            .members(group_id)
            .filter(|member| {
                let own = plain_name(&member.name);
                entry.to.iter().any(|name| plain_name(name) == own)
            })
            .map(|member| member.id.clone())
            .collect();
        let auto = !pool.is_empty() || entry.to.iter().any(|name| is_any_member(name));
        for (index, card) in (0..).zip(&entry.cards) {
            let Some(holder) = holder_of(state, group_id, *card) else {
                continue;
            };
            if holder.returned || returned.contains_key(&holder.id) || holder.status == "completed"
            {
                continue;
            }
            // A hand-off that never got a run has nothing to wait for.
            let running = holder.status == "running"
                && state
                    .group_requests
                    .iter()
                    .any(|request| request.agent_id == holder.agent_id && request.is_running());
            let name = state
                .agent(&holder.agent_id)
                .map(|agent| agent.name.clone())
                .unwrap_or_default();
            returned.insert(
                holder.id.clone(),
                (
                    Returning {
                        task: entry.task.clone(),
                        pool: (!pool.is_empty()).then(|| pool.clone()),
                        manual: !auto,
                        position: entry.position.map(|position| position + index),
                    },
                    running,
                ),
            );
            let mut values = vec![("card", json!(card)), ("name", json!(name))];
            let text = match by {
                None if running => msg(
                    "You took card #{card} back from @{name}. It goes to To do once the run stops.",
                    &values,
                ),
                None => msg(
                    "You took card #{card} back from @{name}; it waits in To do.",
                    &values,
                ),
                Some(by) => {
                    values.insert(0, ("by", json!(by)));
                    values.push(("reason", json!(entry.reason)));
                    msg(
                        if running {
                            "@{by} took card #{card} back from @{name}. It goes to To do once the run stops: {reason}"
                        } else {
                            "@{by} took card #{card} back from @{name}; it waits in To do: {reason}"
                        },
                        &values,
                    )
                }
            };
            notes.push(stamp.note(text));
            if running {
                cancels.push(Cancel {
                    members: vec![name],
                    reason: entry.reason.clone(),
                    quiet: true,
                });
            }
        }
    }
    if returned.is_empty() {
        return cancels;
    }
    for task in &mut state.tasks {
        if let Some((returning, running)) = returned.remove(&task.id) {
            task.returning = Some(returning);
            if !running {
                task.status = "stopped".into();
            }
        }
    }
    state.log_mut(group_id).extend(notes);
    state.updated_at = stamp.at.into();
    arrive_returned_cards(state);
    cancels
}
