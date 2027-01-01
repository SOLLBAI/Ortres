#![allow(dead_code)]
//! Port of `apps/server/src/team/teamDocument.ts` lines 632–936 (part 3).

use std::collections::{BTreeMap, HashMap, HashSet};

use ortres_shared::js_text::{js_trim, js_trim_end};
use ortres_shared::team_planning::TeamMemberStatus;
use ortres_shared::team_reach::{Link, Reach, longest_path};
use ortres_shared::team_work::{
    CardTask, card_holders, card_of_key, card_reference, card_work, member_has_work_out,
    member_held_after_failure, same_card_work, same_team_work,
};
use serde_json::{Value, json};

use super::board_and_rules::running_handoff_task;
use super::build_member_brief::{WorkflowPreview, stable_id, workflow_signature};
use super::{
    TeamDocument, TeamDocumentAgent, TeamDocumentGroup, TeamDocumentTask, TeamProposal,
    TeamTaskPlanProposal, TeamWorkflowProposal, manager_id_of,
};

pub fn workflow_proposal(
    group: &TeamDocumentGroup,
    manager_id: &str,
    members: &[TeamDocumentAgent],
    preview: &WorkflowPreview,
    at: &str,
) -> TeamWorkflowProposal {
    let current_instructions: HashMap<&str, &str> = members
        .iter()
        .map(|member| (member.id.as_str(), member.instructions.as_str()))
        .collect();
    let prompt_count = preview
        .agents
        .iter()
        .filter(|agent| {
            agent.instructions.as_deref().is_some_and(|instructions| {
                current_instructions.get(agent.id.as_str()) != Some(&instructions)
            })
        })
        .count();
    let signature = workflow_signature(&group.id, &preview.mermaid);
    let plural = if prompt_count == 1 { "" } else { "s" };
    TeamWorkflowProposal {
        id: stable_id("team-proposal", &[&group.id, "workflow", &signature]),
        kind: "workflow".to_string(),
        created_by: manager_id.to_string(),
        created_at: at.to_string(),
        summary: if prompt_count == 0 {
            "Workflow waiting for the user's approval.".to_string()
        } else {
            format!(
                "Workflow waiting for the user's approval; it replaces {prompt_count} member prompt{plural} as well as the links."
            )
        },
        mermaid: preview.mermaid.clone(),
        signature,
        edges: preview.edges.clone(),
        agents: preview.agents.clone(),
    }
}

pub fn task_plan_proposal(
    group: &TeamDocumentGroup,
    manager_id: &str,
    goal: &str,
    tasks: &[TeamDocumentTask],
    signature: &str,
    at: &str,
) -> TeamTaskPlanProposal {
    TeamTaskPlanProposal {
        id: stable_id("team-proposal", &[&group.id, signature]),
        kind: "tasks".to_string(),
        created_by: manager_id.to_string(),
        created_at: at.to_string(),
        summary: format!(
            "Task plan waiting for the user's approval ({} tasks).",
            tasks.len()
        ),
        goal: Some(goal.to_string()),
        signature: signature.to_string(),
        tasks: tasks.to_vec(),
    }
}

impl From<TeamTaskPlanProposal> for TeamProposal {
    fn from(proposal: TeamTaskPlanProposal) -> Self {
        Self::Tasks {
            id: proposal.id,
            created_by: proposal.created_by,
            created_at: proposal.created_at,
            summary: proposal.summary,
            goal: proposal.goal,
            signature: proposal.signature,
            tasks: proposal.tasks,
        }
    }
}

impl From<TeamWorkflowProposal> for TeamProposal {
    fn from(proposal: TeamWorkflowProposal) -> Self {
        Self::Workflow {
            id: proposal.id,
            created_by: proposal.created_by,
            created_at: proposal.created_at,
            summary: proposal.summary,
            mermaid: proposal.mermaid,
            signature: proposal.signature,
            edges: proposal.edges,
            agents: proposal.agents,
        }
    }
}

/// A concise error telling the manager exactly why the code cannot be applied.
pub fn workflow_failure_message(preview: &WorkflowPreview) -> String {
    format!("The workflow was not applied. {}", preview.issues.join(" "))
}

/// The team chat's default for how many hand-offs one user message may set off (managerPackage).
const DEFAULT_HANDOFF_LIMIT: u64 = 6;

/// Member states that mean work is still underway, so the workflow must stay as it is.
const WORKING_MEMBER_STATUSES: [TeamMemberStatus; 4] = [
    TeamMemberStatus::Running,
    TeamMemberStatus::Planning,
    TeamMemberStatus::Waiting,
    TeamMemberStatus::Blocked,
];

/// A task that has not finished yet. A paused team can still have one in flight.
const ACTIVE_TASK_STATUSES: [&str; 2] = ["queued", "running"];

/// Trimmed, non-empty names, each once, in order.
fn unique_names<'a>(names: &[&'a str]) -> Vec<&'a str> {
    let mut unique: Vec<&str> = Vec::new();
    for name in names.iter().map(|name| js_trim(name)) {
        if !name.is_empty() && !unique.contains(&name) {
            unique.push(name);
        }
    }
    unique
}

/// "Alex", "Alex and Bao", "Alex, Bao and Cy": the people named in a refusal.
fn member_name_list(names: &[&str]) -> String {
    let unique = unique_names(names);
    match unique.as_slice() {
        [] => String::new(),
        [only] => (*only).to_string(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The one refusal every workflow write returns while a team works, naming who still has to
/// finish so the model stops retrying and the user knows what to wait for.
pub fn team_workflow_running_message(names: &[&str]) -> String {
    let unique = unique_names(names);
    let list = member_name_list(&unique);
    if list.is_empty() {
        return "The team is running. The workflow can't be changed until it finishes. Try again after the run.".to_string();
    }
    let verb = if unique.len() == 1 { "is" } else { "are" };
    format!(
        "The team is running ({list} {verb} working). The workflow can't be changed until they finish. Try again after the run."
    )
}

/// Why a team's workflow cannot be applied right now, or null when it can. Every write path to the
/// workflow uses this, including the caller's own turn: nobody redesigns the graph mid-run.
/// `live_working_member_ids` holds members whose real session is running or waiting on an approval
/// or question, which the team document may not mark yet.
pub fn team_workflow_lock_reason(
    doc: &TeamDocument,
    group_id: &str,
    live_working_member_ids: &HashSet<String>,
) -> Option<String> {
    let members: Vec<&TeamDocumentAgent> = doc
        .agents
        .iter()
        .filter(|agent| agent.group_id.as_deref() == Some(group_id))
        .collect();
    let working: HashSet<&str> = members
        .iter()
        .filter(|member| {
            WORKING_MEMBER_STATUSES.contains(&member.status)
                || live_working_member_ids.contains(&member.id)
        })
        .map(|member| member.id.as_str())
        .collect();
    let member_ids: HashSet<&str> = members.iter().map(|member| member.id.as_str()).collect();
    let active_task_member_ids: HashSet<&str> = doc
        .tasks
        .iter()
        .filter(|task| {
            member_ids.contains(task.agent_id.as_str())
                && ACTIVE_TASK_STATUSES.contains(&task.status.as_str())
        })
        .map(|task| task.agent_id.as_str())
        .collect();
    if working.is_empty() && active_task_member_ids.is_empty() {
        return None;
    }
    let names: Vec<&str> = members
        .iter()
        .filter(|member| {
            working.contains(member.id.as_str())
                || active_task_member_ids.contains(member.id.as_str())
        })
        .map(|member| member.name.as_str())
        .collect();
    Some(team_workflow_running_message(&names))
}

/// `doc.groupRequests`, empty unless it is an array.
pub(super) fn group_requests(doc: &TeamDocument) -> &[Value] {
    doc.extra
        .get("groupRequests")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

pub(super) fn field<'a>(request: &'a Value, name: &str) -> Option<&'a str> {
    request.get(name).and_then(Value::as_str)
}

fn is_running_for(request: &Value, agent_id: &str) -> bool {
    field(request, "status") == Some("running") && field(request, "agentId") == Some(agent_id)
}

/// Why a hand-off from this member's running team-chat turn would not be sent, or null when it
/// would. The team chat refuses hand-offs past the team's hand-off limit when the call completes;
/// saying so here keeps the manager from telling the user work was handed out when none was.
pub fn handoff_refusal(
    doc: &TeamDocument,
    group: &TeamDocumentGroup,
    member_id: &str,
    thread_id: &str,
) -> Option<String> {
    let running: Vec<&Value> = group_requests(doc)
        .iter()
        .filter(|request| is_running_for(request, member_id))
        .collect();
    let request = running
        .iter()
        .find(|candidate| field(candidate, "threadId") == Some(thread_id))
        .or_else(|| running.last())?;
    let limit = group
        .handoff_limit
        .as_ref()
        .and_then(Value::as_f64)
        .filter(|raw| raw.fract() == 0.0 && *raw >= 1.0)
        .unwrap_or(DEFAULT_HANDOFF_LIMIT as f64)
        .max(longest_path(&links_of(doc, group)) as f64);
    let depth = request.get("depth").and_then(Value::as_f64).unwrap_or(0.0) + 1.0;
    if depth <= limit {
        return None;
    }
    Some(format!(
        "Not sent: this request already went through {limit} hand-offs, the team's limit, so nothing was handed out and no member will get this task. Don't hand out again this turn. Tell the user in one or two lines what is done and what is left; they can reply in the team chat to carry on."
    ))
}

pub(super) fn handoff_name(name: &str) -> String {
    let name = js_trim(name);
    js_trim(name.strip_prefix('@').unwrap_or(name)).to_lowercase()
}

fn work_headline(task: &str) -> String {
    let first = js_trim(js_trim(task).split('\n').next().unwrap_or_default());
    let units: Vec<u16> = first.encode_utf16().collect();
    if units.len() <= 80 {
        return first.to_string();
    }
    format!("{}…", js_trim_end(&String::from_utf16_lossy(&units[..79])))
}

fn team_member<'a>(
    doc: &'a TeamDocument,
    group: &TeamDocumentGroup,
    target: &str,
) -> Option<&'a TeamDocumentAgent> {
    doc.agents.iter().find(|candidate| {
        candidate.group_id.as_deref() == Some(group.id.as_str())
            && handoff_name(&candidate.name) == handoff_name(target)
    })
}

/// Why these hand-offs give a board card (`card #5`) a member already holds, or one card to two
/// members; `None` when none do. `tasks` are `(to, task)` pairs.
pub fn handoff_duplicate_refusal(
    doc: &TeamDocument,
    group: &TeamDocumentGroup,
    caller_agent_id: &str,
    tasks: &[(&str, &str)],
) -> Option<String> {
    let twice = tasks.iter().enumerate().find(|(index, (_, task))| {
        tasks[..*index]
            .iter()
            .any(|(_, other)| same_team_work(other, task))
    });
    if let Some((card, task)) =
        twice.and_then(|(_, (_, task))| card_reference(task).map(|card| (card, task)))
    {
        return Some(format!(
            "Not sent: this call gives card #{card} (\"{}\") to more than one member. Nothing was handed out. One member per card: give it to a single member, or make each member's part a card of its own by not naming the card.",
            work_headline(task)
        ));
    }
    // A held run (interrupted, waiting for Continue) does not hold its card: handing it on is a
    // take-over.
    let held: HashSet<&str> = group_requests(doc)
        .iter()
        .filter(|request| {
            field(request, "status") == Some("running") && request.get("interrupted").is_some()
        })
        .filter_map(|request| field(request, "agentId"))
        .collect();
    let member_name = |agent_id: &str| {
        doc.agents
            .iter()
            .rfind(|agent| {
                agent.id == agent_id && agent.group_id.as_deref() == Some(group.id.as_str())
            })
            .map(|agent| agent.name.as_str())
    };
    tasks.iter().find_map(|(to, work)| {
        let (owner, name) = doc.tasks.iter().find_map(|task| {
            if !ACTIVE_TASK_STATUSES.contains(&task.status.as_str())
                || task.queue.is_some()
                || task.agent_id == caller_agent_id
                || held.contains(task.agent_id.as_str())
            {
                return None;
            }
            let name = member_name(&task.agent_id)?;
            (handoff_name(name) != handoff_name(to)
                && same_card_work(&task.title, task.card, work))
            .then_some((task, name))
        })?;
        let card = card_reference(work)?;
        Some(format!(
            "Not sent: {name} already holds card #{card} (\"{}\"). Nothing was handed out. One member per card: wait for {name}'s reply instead of handing that card to someone else. Hand out other work, or end your turn without writing anything if nothing else needs doing.",
            work_headline(&owner.title)
        ))
    })
}

/// What `queueKeyCheck` answers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueueKeyCheck {
    pub refusal: Option<String>,
    pub warning: Option<String>,
}

/// Refuses a `team_queue_send`/edit whose key a member already took, so the tool never answers
/// "goes to X next" for work the team chat skips; warns when a send targets a member held after a
/// model failure. An unknown key passes: it may be queued earlier in the same turn.
pub fn queue_key_check(
    doc: &TeamDocument,
    group: &TeamDocumentGroup,
    key: &str,
    send_to: Option<&str>,
) -> QueueKeyCheck {
    let card = card_of_key(key);
    let wanted = js_trim(key).to_lowercase();
    let entries: Vec<&TeamDocumentTask> = doc
        .tasks
        .iter()
        .filter(|task| {
            task.queue.as_ref().is_some_and(|queue| {
                queue.group_id == group.id
                    && match card {
                        None => js_trim(&queue.key).to_lowercase() == wanted,
                        Some(card) => task.card == Some(card),
                    }
            })
        })
        .collect();
    let waiting = entries.iter().any(|task| task.status == "queued");
    if let Some(taken) = entries.last().filter(|_| !waiting) {
        let taker = doc
            .agents
            .iter()
            .find(|agent| agent.id == taken.agent_id)
            .map_or_else(String::new, |agent| format!(": {} took it", agent.name));
        return QueueKeyCheck {
            refusal: Some(format!(
                "Not changed: \"{key}\" already left the queue{taker} and its task is {}. Nothing was sent or edited. Read that member's reply instead of sending the work again; to give the same work to another member, hand it out with team_send.",
                taken.status
            )),
            warning: None,
        };
    }
    let held = send_to
        .and_then(|send_to| team_member(doc, group, send_to))
        .filter(|target| {
            member_held_after_failure(
                group_requests(doc),
                &target.id,
                &target.provider_instance_id,
                &target.model,
            )
        });
    QueueKeyCheck {
        refusal: None,
        warning: held.map(|target| {
            format!(
                "{}'s last run failed on the model it still runs, so the queue gives it nothing until the user changes its model, and \"{key}\" waits until then. If the user says the problem is fixed without a model change, hand it to them with team_send instead.",
                target.name
            )
        }),
    }
}

impl CardTask for TeamDocumentTask {
    fn title(&self) -> &str {
        &self.title
    }

    fn agent_id(&self) -> &str {
        &self.agent_id
    }

    fn assigned_by(&self) -> Option<&str> {
        self.assigned_by.as_deref()
    }

    fn takeover(&self) -> bool {
        self.takeover == Some(true)
    }
}

/// The tasks that decide one of a team's board cards (`cardWork`), oldest first.
pub(super) fn card_tasks<'a>(
    doc: &'a TeamDocument,
    group: &TeamDocumentGroup,
    card: u64,
) -> Vec<&'a TeamDocumentTask> {
    let in_group: HashSet<&str> = doc
        .agents
        .iter()
        .filter(|agent| agent.group_id.as_deref() == Some(group.id.as_str()))
        .map(|agent| agent.id.as_str())
        .collect();
    let on_card: Vec<&TeamDocumentTask> = doc
        .tasks
        .iter()
        .filter(|task| {
            task.card == Some(card)
                && (task
                    .queue
                    .as_ref()
                    .is_some_and(|queue| queue.group_id == group.id)
                    || in_group.contains(task.agent_id.as_str()))
        })
        .collect();
    card_work(&on_card)
}

pub(super) fn unique_cards(cards: &[u64]) -> Vec<u64> {
    let mut unique = Vec::new();
    for &card in cards {
        if !unique.contains(&card) {
            unique.push(card);
        }
    }
    unique
}

pub(super) fn card_list(cards: &[u64]) -> String {
    cards
        .iter()
        .map(|card| format!("card #{card}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Why cards a call names cannot be used: none of them may be missing from the team's board.
/// `promised` are the numbers told to the manager whose cards the team chat has not made yet.
pub fn missing_card_refusal(
    doc: &TeamDocument,
    group: &TeamDocumentGroup,
    tool: &str,
    cards: &[u64],
    promised: &BTreeMap<u64, String>,
) -> Option<String> {
    let mut missing = unique_cards(cards);
    missing.retain(|card| !promised.contains_key(card) && card_tasks(doc, group, *card).is_empty());
    if missing.is_empty() {
        return None;
    }
    let verb = if missing.len() == 1 { "is" } else { "are" };
    Some(format!(
        "Nothing was sent: {} {verb} not on the team's board. Use a number shown in To do, or {tool} the work itself with a team_send line `@name: what to do`.",
        card_list(&missing)
    ))
}

/// Why a manager cannot take cards back to To do: only the manager may, and each card must be on
/// the board, handed to a member, and not already back in To do.
pub fn return_refusal(
    doc: &TeamDocument,
    group: &TeamDocumentGroup,
    member_id: &str,
    cards: &[u64],
) -> Option<String> {
    if manager_id_of(group).as_deref() != Some(member_id) {
        return Some("Only the team manager can return a card.".to_string());
    }
    if let Some(missing) = missing_card_refusal(doc, group, "hand", cards, &BTreeMap::new()) {
        return Some(missing);
    }
    let latest_on = |card: u64| {
        card_holders(&card_tasks(doc, group, card), Some(member_id))
            .last()
            .copied()
    };
    let mut in_todo = unique_cards(cards);
    in_todo.retain(|&card| {
        latest_on(card).is_none_or(|latest| {
            (latest.queue.is_some() && latest.status == "queued")
                || (latest.returned == Some(true) && latest.status != "completed")
        })
    });
    if !in_todo.is_empty() {
        let verb = if in_todo.len() == 1 { "is" } else { "are" };
        return Some(format!(
            "Nothing was returned: {} {verb} already in To do with nobody on it. Change it with team_queue_edit, or hand it out with team_send `tasks`.",
            card_list(&in_todo)
        ));
    }
    let mut finished = unique_cards(cards);
    finished.retain(|&card| latest_on(card).is_some_and(|latest| latest.status == "completed"));
    if finished.is_empty() {
        return None;
    }
    let verb = if finished.len() == 1 { "is" } else { "are" };
    Some(format!(
        "Nothing was returned: {} {verb} Done. To have more done on that work, hand it out by naming the card, or queue new work.",
        card_list(&finished)
    ))
}

pub fn cancel_refusal(
    doc: &TeamDocument,
    group: &TeamDocumentGroup,
    member_id: &str,
    targets: &[&str],
) -> Option<String> {
    if manager_id_of(group).as_deref() != Some(member_id) {
        return Some("Only the team manager can cancel a member's run.".to_string());
    }
    let mut unknown = Vec::new();
    let mut idle = Vec::new();
    for &target in targets {
        match team_member(doc, group, target) {
            Some(agent) if agent.id != member_id => {
                if !group_requests(doc)
                    .iter()
                    .any(|request| is_running_for(request, &agent.id))
                {
                    idle.push(target);
                }
            }
            _ => unknown.push(target),
        }
    }
    if !unknown.is_empty() {
        let verb = if unknown.len() == 1 { "is" } else { "are" };
        return Some(format!(
            "Nothing was cancelled: {} {verb} not a member you can cancel. Use names exactly as in the team roster.",
            unknown.join(", ")
        ));
    }
    if !idle.is_empty() {
        let verb = if idle.len() == 1 { "has" } else { "have" };
        return Some(format!(
            "Nothing was cancelled: {} {verb} no run going. Cancel only members still working.",
            idle.join(", ")
        ));
    }
    None
}

fn links_of<'a>(doc: &'a TeamDocument, group: &TeamDocumentGroup) -> Vec<Link<'a>> {
    let inside: HashSet<&str> = doc
        .agents
        .iter()
        .filter(|agent| agent.group_id.as_deref() == Some(group.id.as_str()))
        .map(|agent| agent.id.as_str())
        .collect();
    doc.edges
        .iter()
        .filter(|edge| {
            inside.contains(edge.source.as_str()) && inside.contains(edge.target.as_str())
        })
        .map(|edge| Link {
            source: &edge.source,
            target: &edge.target,
            kind: edge.kind.as_str(),
        })
        .collect()
}

/// Whom a member reaches with the task it works on now.
pub fn reach_of<'a>(
    doc: &'a TeamDocument,
    group: &'a TeamDocumentGroup,
    member_id: &'a str,
) -> Reach<'a> {
    let mut above: Vec<&str> = Vec::new();
    let mut seen = HashSet::new();
    let mut next = running_handoff_task(doc, member_id);
    while let Some(id) = next.filter(|id| seen.insert(*id)) {
        let task = doc.tasks.iter().find(|task| task.id == id);
        above.extend(task.and_then(|task| task.assigned_by.as_deref()));
        next = task.and_then(|task| task.parent_task_id.as_deref());
    }
    Reach {
        member: member_id,
        manager: group.deputy_id.as_deref().or(group.leader_id.as_deref()),
        members: doc
            .agents
            .iter()
            .filter(|agent| agent.group_id.as_deref() == Some(group.id.as_str()))
            .map(|agent| (agent.id.as_str(), agent.name.as_str()))
            .collect(),
        links: links_of(doc, group),
        above,
    }
}

/// Why these hand-off targets break "one task at a time per member", or null when none do.
pub fn handoff_target_refusal(
    doc: &TeamDocument,
    group: &TeamDocumentGroup,
    member_id: &str,
    targets: &[&str],
) -> Option<String> {
    let names: Vec<String> = targets.iter().map(|target| handoff_name(target)).collect();
    let twice: Vec<&str> = targets
        .iter()
        .enumerate()
        .filter(|(index, _)| {
            names.iter().filter(|name| **name == names[*index]).count() > 1
                && names.iter().position(|name| *name == names[*index]) == Some(*index)
        })
        .map(|(_, target)| *target)
        .collect();
    if !twice.is_empty() {
        return Some(format!(
            "Not sent: one task per member at a time, but this call gives {} more than one. Nothing was handed out. Send again with a single task for each member, and hand out the next one when it reports back.",
            twice.join(", ")
        ));
    }
    let others =
        |target: &&str| team_member(doc, group, target).filter(|agent| agent.id != member_id);
    let paused: Vec<&str> = targets
        .iter()
        .copied()
        .filter(|target| {
            others(target).is_some_and(|agent| agent.paused_by_user == Some(Value::Bool(true)))
        })
        .collect();
    if !paused.is_empty() {
        let single = paused.len() == 1;
        let verb = if single { "is" } else { "are" };
        let them = if single { "it" } else { "them" };
        return Some(format!(
            "Not sent: {} {verb} paused by the user, so nothing was handed out. The user resumes {them}; give the work to another member.",
            paused.join(", ")
        ));
    }
    let work = json!({ "groupRequests": group_requests(doc), "tasks": doc.tasks });
    let busy: Vec<&str> = targets
        .iter()
        .copied()
        .filter(|target| others(target).is_some_and(|agent| member_has_work_out(&work, &agent.id)))
        .collect();
    if busy.is_empty() {
        return None;
    }
    let single = busy.len() == 1;
    let works = if single { "works" } else { "work" };
    let members = if single {
        "that member"
    } else {
        "those members"
    };
    let members_are = if single {
        "that member is"
    } else {
        "those members are"
    };
    Some(format!(
        "Not sent: {} still {works} on a task, and a member takes one task at a time. Nothing was handed out. If this was new work for {members}, hand it out when the reply comes back. If you meant to correct work {members_are} running, you cannot queue a correction behind it: use team_cancel to stop the run first, and on a free member the correction goes out at once.",
        busy.join(", ")
    ))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::super::build_member_brief::tests::{AT, base_doc, group};
    use super::*;

    fn running(agent_id: &str, depth: u64) -> Value {
        json!({
            "id": format!("r-{agent_id}"), "groupId": "team-1", "agentId": agent_id,
            "threadId": format!("thread-{agent_id}"), "status": "running", "depth": depth,
        })
    }

    fn with_requests(requests: Vec<Value>) -> TeamDocument {
        let mut doc = base_doc();
        doc.extra
            .insert("groupRequests".into(), Value::Array(requests));
        doc
    }

    fn targets_refusal(doc: &TeamDocument, targets: &[&str]) -> Option<String> {
        handoff_target_refusal(doc, &group(), "m", targets)
    }

    fn hand_off(doc: &TeamDocument, group: &TeamDocumentGroup) -> Option<String> {
        handoff_refusal(doc, group, "m", "thread-m")
    }

    #[test]
    fn refuses_a_hand_off_past_the_teams_limit() {
        let past = with_requests(vec![running("m", 6)]);
        assert!(
            hand_off(&past, &group())
                .expect("refusal")
                .contains("Not sent")
        );
        let within = with_requests(vec![running("m", 5)]);
        assert_eq!(hand_off(&within, &group()), None);
    }

    #[test]
    fn uses_the_teams_own_limit() {
        let doc = with_requests(vec![running("m", 2)]);
        let mut limited = group();
        limited.handoff_limit = Some(json!(2));
        assert!(hand_off(&doc, &limited).is_some());
        limited.handoff_limit = Some(json!(3));
        assert_eq!(hand_off(&doc, &limited), None);
    }

    #[test]
    fn lets_the_hand_off_through_without_a_running_request() {
        assert_eq!(hand_off(&base_doc(), &group()), None);
        let mut finished = running("m", 9);
        finished["status"] = json!("done");
        assert_eq!(hand_off(&with_requests(vec![finished]), &group()), None);
    }

    #[test]
    fn refuses_a_call_that_gives_one_member_two_tasks() {
        let refusal =
            targets_refusal(&base_doc(), &["Worker", "Other", "@worker"]).expect("refusal");
        assert!(refusal.contains("Not sent"));
        assert!(refusal.contains("Worker"));
        assert!(!refusal.contains("Other"));
    }

    #[test]
    fn refuses_a_member_the_user_paused() {
        let mut doc = base_doc();
        for agent in &mut doc.agents {
            if agent.id == "w" {
                agent.paused_by_user = Some(json!(true));
            }
        }
        let refusal = targets_refusal(&doc, &["Worker"]).expect("refusal");
        assert!(refusal.contains("Worker is paused by the user"));
        assert!(refusal.contains("give the work to another member"));
        assert_eq!(targets_refusal(&doc, &["Other"]), None);
    }

    #[test]
    fn refuses_a_member_still_working_and_lets_free_members_through() {
        let doc = with_requests(vec![running("m", 0), running("w", 0)]);
        let refusal = targets_refusal(&doc, &["Worker"]).expect("refusal");
        assert!(refusal.contains("Worker still works"));
        assert!(refusal.contains("team_cancel"));
        assert!(refusal.contains("hand it out when the reply comes back"));
        assert_eq!(targets_refusal(&doc, &["Other"]), None);
        let mut request = running("w", 0);
        request["status"] = json!("done");
        let mut done = with_requests(vec![request]);
        done.tasks.clear();
        assert_eq!(targets_refusal(&done, &["Worker"]), None);
    }

    #[test]
    fn refuses_a_member_with_a_task_still_waiting() {
        let mut doc = base_doc();
        doc.tasks[0].started_at = AT.into();
        assert!(
            targets_refusal(&doc, &["Worker"])
                .expect("refusal")
                .contains("Worker still works")
        );
        doc.tasks[0].status = "failed".into();
        assert_eq!(targets_refusal(&doc, &["Worker"]), None);
    }

    #[test]
    fn lets_the_manager_cancel_only_working_members() {
        let doc = with_requests(vec![running("w", 1)]);
        assert_eq!(cancel_refusal(&doc, &group(), "m", &["@worker"]), None);
        let refusal = |member: &str, targets: &[&str]| {
            cancel_refusal(&doc, &group(), member, targets).expect("refusal")
        };
        assert!(refusal("w", &["Other"]).contains("Only the team manager"));
        assert!(refusal("m", &["Nobody"]).contains("not a member you can cancel"));
        assert!(refusal("m", &["Manager"]).contains("not a member you can cancel"));
        assert!(refusal("m", &["Worker", "Other"]).contains("Other has no run going"));
    }

    const ISSUE: &str = "Fix GitHub issue #565: Timeline minimap shows every prompt";

    fn on_card(id: &str, agent_id: &str, card: u64, status: &str) -> TeamDocumentTask {
        serde_json::from_value(json!({
            "id": id, "agentId": agent_id, "title": "Fix the login", "status": status,
            "progress": 0, "startedAt": AT, "finishedAt": null, "result": "", "card": card,
        }))
        .expect("task")
    }

    fn holding(agent_id: &str, status: &str) -> TeamDocument {
        let mut task = on_card(&format!("t-{agent_id}"), agent_id, 5, status);
        task.title = ISSUE.to_string();
        let mut doc = base_doc();
        doc.tasks = vec![task];
        doc
    }

    fn duplicate(doc: &TeamDocument, tasks: &[(&str, &str)]) -> Option<String> {
        handoff_duplicate_refusal(doc, &group(), "m", tasks)
    }

    #[test]
    fn refuses_handing_a_card_another_member_holds_but_never_look_alike_work() {
        let doc = holding("w", "running");
        let refusal = duplicate(
            &doc,
            &[("Other", "Continue card #5 on branch fix/issue-565.")],
        )
        .expect("refusal");
        assert!(refusal.contains("Worker already holds card #5"));
        assert!(refusal.contains("end your turn without writing anything"));
        // The same issue without naming the card is a card of its own.
        assert_eq!(duplicate(&doc, &[("Other", ISSUE)]), None);
        // The member holding it may get it again.
        assert_eq!(duplicate(&doc, &[("Worker", "card #5: go on")]), None);
    }

    #[test]
    fn lets_a_held_runs_card_go_to_someone_else_and_a_finished_one() {
        let mut held = holding("w", "running");
        let mut request = running("w", 1);
        request["interrupted"] = json!({ "status": "interrupted" });
        held.extra
            .insert("groupRequests".into(), Value::Array(vec![request]));
        assert_eq!(duplicate(&held, &[("Other", "card #5")]), None);
        let done = holding("w", "completed");
        assert_eq!(duplicate(&done, &[("Other", "card #5")]), None);
    }

    #[test]
    fn lets_a_manager_hand_on_the_card_its_own_take_over_holds() {
        let doc = holding("m", "running");
        assert_eq!(duplicate(&doc, &[("Worker", "card #5")]), None);
    }

    #[test]
    fn refuses_one_call_that_gives_one_card_to_two_members() {
        let refusal = duplicate(
            &base_doc(),
            &[
                ("Worker", "card #5: the fix"),
                ("Other", "card #5: the same fix"),
            ],
        )
        .expect("refusal");
        assert!(refusal.contains("gives card #5"));
        assert!(refusal.contains("more than one member"));
        // Five members each building a UI variant are five cards.
        assert_eq!(
            duplicate(
                &base_doc(),
                &[
                    ("Worker", "Build a landing page variant"),
                    ("Other", "Build a landing page variant"),
                ],
            ),
            None
        );
    }

    #[test]
    fn refuses_a_card_that_is_not_on_the_teams_board() {
        let mut doc = base_doc();
        doc.tasks = vec![on_card("t1", "w", 3, "running")];
        assert_eq!(
            missing_card_refusal(&doc, &group(), "hand", &[3], &BTreeMap::new()),
            None
        );
        assert!(
            missing_card_refusal(&doc, &group(), "hand", &[3, 9], &BTreeMap::new())
                .expect("refusal")
                .contains("card #9 is not on")
        );
    }

    #[test]
    fn lets_only_the_manager_return_a_card_a_member_holds() {
        let mut returned = on_card("t2", "o", 4, "failed");
        returned.returned = Some(true);
        let mut done = on_card("t3", "o", 6, "completed");
        done.returned = Some(true);
        let mut queued = on_card("q1", "m", 5, "queued");
        queued.queue = serde_json::from_value(json!({ "groupId": "team-1", "key": "later" })).ok();
        let mut doc = base_doc();
        doc.tasks = vec![on_card("t1", "w", 3, "running"), returned, done, queued];
        let refusal = |member: &str, card: u64| return_refusal(&doc, &group(), member, &[card]);
        assert_eq!(refusal("m", 3), None);
        assert_eq!(
            refusal("w", 3).as_deref(),
            Some("Only the team manager can return a card.")
        );
        assert!(refusal("m", 4).expect("4").contains("already in To do"));
        assert!(refusal("m", 5).expect("5").contains("already in To do"));
        assert!(refusal("m", 6).expect("6").contains("card #6 is Done"));
        assert!(refusal("m", 8).expect("8").contains("card #8 is not on"));
    }

    #[test]
    fn refuses_a_taken_queue_key_and_warns_about_a_held_member() {
        let mut taken = on_card("q1", "w", 1, "running");
        taken.queue = serde_json::from_value(json!({ "groupId": "team-1", "key": "later" })).ok();
        let mut doc = base_doc();
        doc.tasks = vec![taken];
        let refusal = queue_key_check(&doc, &group(), " LATER ", None)
            .refusal
            .expect("refusal");
        assert!(
            refusal.contains("already left the queue: Worker took it and its task is running.")
        );
        assert_eq!(
            queue_key_check(&doc, &group(), "new", Some("Worker")),
            QueueKeyCheck::default()
        );
        doc.extra.insert(
            "groupRequests".into(),
            json!([{ "agentId": "w", "status": "failed", "failedOn": "codex\u{0}gpt-5" }]),
        );
        let warning = queue_key_check(&doc, &group(), "new", Some("@worker"))
            .warning
            .expect("warning");
        assert!(warning.starts_with("Worker's last run failed on the model it still runs"));
    }
}
