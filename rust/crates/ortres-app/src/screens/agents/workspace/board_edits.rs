//! What the user does to the cards on the board and to the manager's proposals (`groupChat.ts`,
//! `teamReturn.ts`, `teamWorkspaceSync.ts`).

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use super::cards::{
    board_tasks, card_holders, card_number, card_text, is_waiting_in_queue, number_cards,
};
use super::document::{agent, by_id, flag, group, list, list_mut, manager_id, some_text, text};
use super::edits::{add_tombstones, item_mut, set_updated};
use super::lock::lock_reason;

const CARD_RETURNED: &str = "The user took this card back to To do.";
const RETURNS_LATER: &str =
    "You took card #{card} back from @{name}. It goes to To do once the run stops.";
const RETURNED: &str = "You took card #{card} back from @{name}; it waits in To do.";

/// What the server is told after a change here.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Stops {
    /// The threads whose run ends.
    pub threads: Vec<String>,
    /// The team requests that are over.
    pub requests: Vec<String>,
}

fn runs(request: &Value) -> bool {
    text(request, "status") == "running"
}

/// The runs that end when this task is marked as done.
pub fn stops_of_completing(doc: &Value, task_id: &str) -> Stops {
    let mut stops = Stops::default();
    if by_id(list(doc, "tasks"), task_id)
        .is_none_or(|task| matches!(text(task, "status"), "completed" | "queued"))
    {
        return stops;
    }
    for request in list(doc, "groupRequests") {
        if !runs(request) || some_text(request, "handoffTaskId") != Some(task_id) {
            continue;
        }
        stops.requests.push(text(request, "id").to_owned());
        if let Some(thread) = some_text(request, "threadId")
            && request.get("interrupted").is_none()
            && !stops.threads.iter().any(|held| held == thread)
        {
            stops.threads.push(thread.to_owned());
        }
    }
    stops
}

/// `completeTeamTask`: the task is done, and its member is free again.
pub fn complete(doc: &mut Value, task_id: &str, at: &str) {
    let Some(member) = by_id(list(doc, "tasks"), task_id)
        .filter(|task| !matches!(text(task, "status"), "completed" | "queued"))
        .map(|task| text(task, "agentId").to_owned())
    else {
        return;
    };
    if let Some(task) = item_mut(doc, "tasks", task_id) {
        task["status"] = json!("completed");
        task["progress"] = json!(100);
        if some_text(task, "finishedAt").is_none() {
            task["finishedAt"] = json!(at);
        }
    }
    complete_superseded(doc, at);
    if doc.get("groupRequests").is_some() {
        for request in list_mut(doc, "groupRequests").into_iter().flatten() {
            if runs(request)
                && some_text(request, "handoffTaskId") == Some(task_id)
                && let Some(request) = request.as_object_mut()
            {
                request.shift_remove("interrupted");
                request.insert("status".into(), json!("done"));
            }
        }
    }
    let busy = list(doc, "groupRequests").iter().any(|request| {
        text(request, "agentId") == member && runs(request) && request.get("interrupted").is_none()
    });
    if !busy
        && let Some(agent) = item_mut(doc, "agents", &member)
        && text(agent, "status") == "running"
    {
        agent["status"] = json!("idle");
    }
    set_updated(doc);
}

/// `completeSuperseded`: the tasks that finished ones took over are finished too.
fn complete_superseded(doc: &mut Value, at: &str) {
    let tasks = list(doc, "tasks");
    let mut results: HashMap<String, String> = tasks
        .iter()
        .filter(|task| text(task, "status") == "completed" && !flag(task, "takeover"))
        .map(|task| (text(task, "id").to_owned(), text(task, "result").to_owned()))
        .collect();
    loop {
        let more: Vec<(String, String)> = tasks
            .iter()
            .filter_map(|task| {
                let replaced = some_text(task, "supersedes")?;
                let result = results.get(text(task, "id"))?;
                (!results.contains_key(replaced)).then(|| (replaced.to_owned(), result.clone()))
            })
            .collect();
        if more.is_empty() {
            break;
        }
        results.extend(more);
    }
    for task in list_mut(doc, "tasks").into_iter().flatten() {
        if text(task, "status") == "completed" || flag(task, "takeover") {
            continue;
        }
        if let Some(result) = results.get(text(task, "id")) {
            task["status"] = json!("completed");
            task["progress"] = json!(100);
            task["finishedAt"] = json!(at);
            if !result.is_empty() {
                task["result"] = json!(result);
            }
        }
    }
}

/// `holderOf`: the member task that holds a team's card now.
fn holder<'a>(doc: &'a Value, group_id: &str, card: u64) -> Option<&'a Value> {
    let on_card: Vec<&Value> = list(doc, "tasks")
        .iter()
        .filter(|task| {
            card_number(task, "card") == Some(card)
                && !is_waiting_in_queue(task)
                && agent(doc, text(task, "agentId"))
                    .is_some_and(|agent| some_text(agent, "groupId") == Some(group_id))
        })
        .collect();
    let on_card = card_holders(&on_card, group(doc, group_id).and_then(manager_id));
    on_card
        .iter()
        .rfind(|task| text(task, "status") == "running")
        .copied()
        .or_else(|| board_tasks(&on_card).last().copied())
        .or_else(|| on_card.last().copied())
}

/// The task that a Return takes its card from, and its team.
fn returned_from<'a>(doc: &'a Value, task_id: &str) -> Option<(&'a Value, String)> {
    let task = by_id(list(doc, "tasks"), task_id)?;
    let group_id = some_text(agent(doc, text(task, "agentId"))?, "groupId")?;
    let holder = holder(doc, group_id, card_number(task, "card")?)?;
    let settled = flag(holder, "returned")
        || holder.get("returning").is_some()
        || text(holder, "status") == "completed";
    (!settled).then(|| (holder, group_id.to_owned()))
}

/// Its member is on it now; a hand-off that never got a run has nothing to wait for.
fn has_run(doc: &Value, task: &Value) -> bool {
    text(task, "status") == "running"
        && list(doc, "groupRequests")
            .iter()
            .any(|request| runs(request) && text(request, "agentId") == text(task, "agentId"))
}

/// The run that ends when this task's card goes back to To do.
pub fn stops_of_returning(doc: &Value, task_id: &str) -> Stops {
    let mut stops = Stops::default();
    if let Some((holder, group_id)) = returned_from(doc, task_id)
        && has_run(doc, holder)
    {
        for request in list(doc, "groupRequests") {
            if runs(request)
                && text(request, "groupId") == group_id
                && text(request, "agentId") == text(holder, "agentId")
                && !flag(request, "stopRequested")
                && request.get("interrupted").is_none()
                && let Some(thread) = some_text(request, "threadId")
            {
                stops.threads.push(thread.to_owned());
            }
        }
    }
    stops
}

/// `returnTeamCards`, for one card the user takes back. A member still running on it is asked to
/// stop, and the card stays in Working until that run has ended.
pub fn take_back(doc: &mut Value, task_id: &str, at: &str, note_id: &str) {
    let Some((holder, group_id)) = returned_from(doc, task_id) else {
        return;
    };
    let (holder_id, member) = (
        text(holder, "id").to_owned(),
        text(holder, "agentId").to_owned(),
    );
    let running = has_run(doc, holder);
    let name = agent(doc, &member).map_or("", |agent| text(agent, "name"));
    let card = card_number(holder, "card").unwrap_or_default();
    let note = if running { RETURNS_LATER } else { RETURNED }
        .replace("{card}", &card.to_string())
        .replace("{name}", name);
    let manager = group(doc, &group_id)
        .and_then(manager_id)
        .map(str::to_owned);
    if let Some(task) = item_mut(doc, "tasks", &holder_id) {
        task["returning"] = json!({ "manual": true });
        if !running {
            task["status"] = json!("stopped");
        }
    }
    if !doc.get("messages").is_some_and(Value::is_object) {
        doc["messages"] = json!({});
    }
    if let Some(messages) = list_mut(&mut doc["messages"], &group_id) {
        messages.push(json!({
            "id": note_id,
            "role": "system",
            "text": note,
            "at": at,
            "visibility": "group",
        }));
    }
    if running {
        if let Some(manager) = manager.filter(|manager| *manager != member) {
            cancel_runs(doc, &group_id, &member, &manager);
        }
    } else {
        arrive(doc, &holder_id);
    }
    set_updated(doc);
}

/// `applyTeamCancels`, for the one member whose card was taken back.
fn cancel_runs(doc: &mut Value, group_id: &str, member: &str, manager: &str) {
    let mut cancelled = HashSet::new();
    for request in list_mut(doc, "groupRequests").into_iter().flatten() {
        if runs(request)
            && text(request, "groupId") == group_id
            && text(request, "agentId") == member
            && !flag(request, "stopRequested")
        {
            request["stopRequested"] = json!(true);
            request["cancelledBy"] = json!({ "agentId": manager, "reason": CARD_RETURNED });
            cancelled.extend(some_text(request, "handoffTaskId").map(str::to_owned));
        }
    }
    for task in list_mut(doc, "tasks").into_iter().flatten() {
        if cancelled.contains(text(task, "id")) {
            task["cancelled"] = json!(true);
        }
    }
}

/// `arriveReturnedCards`, for one card whose run is over: it waits in To do again.
fn arrive(doc: &mut Value, holder_id: &str) {
    let Some(holder) = item_mut(doc, "tasks", holder_id) else {
        return;
    };
    if let Some(fields) = holder.as_object_mut() {
        fields.shift_remove("returning");
        fields.insert("returned".into(), json!(true));
    }
    let holder = holder.clone();
    let id = format!("{holder_id}:todo");
    let group_id = agent(doc, text(&holder, "agentId"))
        .and_then(|agent| some_text(agent, "groupId"))
        .map(str::to_owned);
    let manager = group_id
        .as_deref()
        .and_then(|id| group(doc, id))
        .and_then(manager_id)
        .map(str::to_owned);
    let (Some(group_id), Some(manager)) = (group_id, manager) else {
        return;
    };
    if by_id(list(doc, "tasks"), &id).is_some() {
        return;
    }
    let queue = holder.get("queue");
    let own_key = queue.and_then(|queue| some_text(queue, "key"));
    let taken = |key: &str| {
        list(doc, "tasks").iter().any(|task| {
            is_waiting_in_queue(task)
                && task.get("queue").is_some_and(|queue| {
                    text(queue, "groupId") == group_id && text(queue, "key") == key
                })
        })
    };
    let key = match own_key.filter(|key| !taken(key)) {
        Some(key) => key.to_owned(),
        None => match card_number(&holder, "card") {
            Some(card) => format!("card-{card}"),
            None => format!("card-{holder_id}"),
        },
    };
    let mut task = json!({
        "id": id,
        "agentId": manager,
        "title": card_text(&holder),
        "status": "queued",
        "progress": 0,
        "startedAt": some_text(&holder, "finishedAt").unwrap_or_else(|| text(&holder, "startedAt")),
        "finishedAt": null,
        "result": "",
        "assignedBy": manager,
        "supersedes": holder_id,
        "queue": { "groupId": group_id, "key": key, "manual": true },
    });
    for key in [
        "card",
        "cardParent",
        "depth",
        "parentTaskId",
        "worktree",
        "workSoFar",
    ] {
        if let Some(value) = holder.get(key) {
            task[key] = value.clone();
        }
    }
    if queue.is_some_and(|queue| flag(queue, "review")) {
        task["queue"]["review"] = json!(true);
    }
    if let Some(tasks) = list_mut(doc, "tasks") {
        let end = tasks
            .iter()
            .rposition(|task| {
                is_waiting_in_queue(task)
                    && task
                        .get("queue")
                        .is_some_and(|queue| text(queue, "groupId") == group_id)
            })
            .map_or(tasks.len(), |last| last + 1);
        tasks.insert(end, task);
    }
}

/// `approveProposal`: the plan or the workflow takes effect at once.
pub fn approve(doc: &mut Value, proposal_id: &str) {
    let Some(proposal) = by_id(list(doc, "proposals"), proposal_id).cloned() else {
        return;
    };
    if text(&proposal, "kind") == "workflow" {
        let team = agent(doc, text(&proposal, "createdBy"))
            .and_then(|agent| some_text(agent, "groupId"))
            .or_else(|| {
                list(&proposal, "agents")
                    .iter()
                    .find_map(|member| some_text(agent(doc, text(member, "id"))?, "groupId"))
            });
        if team.is_some_and(|team| lock_reason(doc, team).is_some()) {
            return;
        }
        apply_workflow(doc, &proposal);
    } else {
        let known: HashSet<String> = list(doc, "tasks")
            .iter()
            .map(|task| text(task, "id").to_owned())
            .collect();
        if let Some(tasks) = list_mut(doc, "tasks") {
            tasks.extend(
                list(&proposal, "tasks")
                    .iter()
                    .filter(|task| !known.contains(text(task, "id")))
                    .cloned(),
            );
        }
        number_cards(doc);
    }
    reject(doc, proposal_id);
}

/// `applyWorkflowProposal`
pub fn apply_workflow(doc: &mut Value, proposal: &Value) {
    let members = list(proposal, "agents");
    let team: HashSet<&str> = members
        .iter()
        .map(|member| text(member, "id"))
        .chain(
            list(proposal, "edges")
                .iter()
                .flat_map(|edge| [text(edge, "source"), text(edge, "target")]),
        )
        .collect();
    for member in members {
        let Some(agent) = item_mut(doc, "agents", text(member, "id")) else {
            continue;
        };
        for key in ["parentId", "instructions", "x", "y"] {
            if let Some(value) = member.get(key) {
                agent[key] = value.clone();
            }
        }
    }
    if let Some(edges) = list_mut(doc, "edges") {
        edges.retain(|edge| {
            !(team.contains(text(edge, "source")) && team.contains(text(edge, "target")))
        });
        edges.extend(list(proposal, "edges").iter().cloned());
    }
}

/// `rejectProposal`: takes the proposal away for good.
pub fn reject(doc: &mut Value, proposal_id: &str) {
    if by_id(list(doc, "proposals"), proposal_id).is_none() {
        return;
    }
    if let Some(proposals) = list_mut(doc, "proposals") {
        proposals.retain(|proposal| text(proposal, "id") != proposal_id);
    }
    add_tombstones(doc, "proposals", &[proposal_id.to_owned()]);
    set_updated(doc);
}
