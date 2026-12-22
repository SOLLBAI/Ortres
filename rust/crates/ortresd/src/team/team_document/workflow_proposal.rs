#![allow(dead_code)]
//! Port of `apps/server/src/team/teamDocument.ts` lines 632–936 (part 3).

use std::collections::{HashMap, HashSet};

use ortres_shared::js_text::{js_trim, js_trim_end};
use ortres_shared::team_planning::TeamMemberStatus;
use ortres_shared::team_work::member_has_work_out;
use serde_json::{Value, json};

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
fn team_workflow_running_message(names: &[&str]) -> String {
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
fn group_requests(doc: &TeamDocument) -> &[Value] {
    doc.extra
        .get("groupRequests")
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn field<'a>(request: &'a Value, name: &str) -> Option<&'a str> {
    request.get(name).and_then(Value::as_str)
}

fn is_running_for(request: &Value, agent_id: &str) -> bool {
    field(request, "status") == Some("running") && field(request, "agentId") == Some(agent_id)
}

/// Why a hand-off from this member's running team-chat turn would not be sent, or null when it
/// would. The team chat refuses hand-offs past the team's hand-off limit when the call completes;
/// saying so here keeps the manager from telling the user work was handed out when none was.
/// `handoff_limit` is the group's raw `handoffLimit`, which `TeamDocumentGroup` does not carry.
pub fn handoff_refusal(
    doc: &TeamDocument,
    handoff_limit: Option<&Value>,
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
    let limit = handoff_limit
        .and_then(Value::as_f64)
        .filter(|raw| raw.fract() == 0.0 && *raw >= 1.0)
        .unwrap_or(DEFAULT_HANDOFF_LIMIT as f64);
    let depth = request.get("depth").and_then(Value::as_f64).unwrap_or(0.0) + 1.0;
    if depth <= limit {
        return None;
    }
    Some(format!(
        "Not sent: this request already went through {limit} hand-offs, the team's limit, so nothing was handed out and no member will get this task. Don't hand out again this turn. Tell the user in one or two lines what is done and what is left; they can reply in the team chat to carry on."
    ))
}

fn handoff_name(name: &str) -> String {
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

/// Why these hand-off targets break "one task at a time per member", or null when none do.
/// `paused_by_user` holds the ids of agents with `pausedByUser`, which `TeamDocumentAgent` does
/// not carry.
pub fn handoff_target_refusal(
    doc: &TeamDocument,
    group: &TeamDocumentGroup,
    member_id: &str,
    targets: &[&str],
    paused_by_user: &HashSet<String>,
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
            "Not sent: one task per member at a time, but this call gives {} more than one. Nothing was handed out. Send again with a single task for each member, and hand out the next one when it reports back (or queue the rest with team_queue_add).",
            twice.join(", ")
        ));
    }
    let others =
        |target: &&str| team_member(doc, group, target).filter(|agent| agent.id != member_id);
    let paused: Vec<&str> = targets
        .iter()
        .copied()
        .filter(|target| others(target).is_some_and(|agent| paused_by_user.contains(&agent.id)))
        .collect();
    if !paused.is_empty() {
        let single = paused.len() == 1;
        let verb = if single { "is" } else { "are" };
        let them = if single { "it" } else { "them" };
        return Some(format!(
            "Not sent: {} {verb} paused by the user, so nothing was handed out. The user resumes {them}; queue work for other members, or with exclude naming {them}.",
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
    let to = if single { "its name" } else { "their names" };
    let members_are = if single {
        "that member is"
    } else {
        "those members are"
    };
    Some(format!(
        "Not sent: {} still {works} on a task, and a member takes one task at a time. Nothing was handed out. If this was new work for {members}, queue it with team_queue_add and set \"to\" to {to} (without \"to\", any free member takes it), or hand it out when the reply comes back. If you meant to correct work {members_are} running, you cannot queue a correction behind it: use team_cancel to stop the run first, and on a free member the correction goes out at once.",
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
        handoff_target_refusal(doc, &group(), "m", targets, &HashSet::new())
    }

    #[test]
    fn refuses_a_hand_off_past_the_teams_limit() {
        let past = with_requests(vec![running("m", 6)]);
        assert!(
            handoff_refusal(&past, None, "m", "thread-m")
                .expect("refusal")
                .contains("Not sent")
        );
        let within = with_requests(vec![running("m", 5)]);
        assert_eq!(handoff_refusal(&within, None, "m", "thread-m"), None);
    }

    #[test]
    fn uses_the_teams_own_limit() {
        let doc = with_requests(vec![running("m", 2)]);
        assert!(handoff_refusal(&doc, Some(&json!(2)), "m", "thread-m").is_some());
        assert_eq!(
            handoff_refusal(&doc, Some(&json!(3)), "m", "thread-m"),
            None
        );
    }

    #[test]
    fn lets_the_hand_off_through_without_a_running_request() {
        assert_eq!(handoff_refusal(&base_doc(), None, "m", "thread-m"), None);
        let mut finished = running("m", 9);
        finished["status"] = json!("done");
        assert_eq!(
            handoff_refusal(&with_requests(vec![finished]), None, "m", "thread-m"),
            None
        );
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
        doc.tasks.clear();
        let paused = HashSet::from(["w".to_string()]);
        let refusal =
            handoff_target_refusal(&doc, &group(), "m", &["Worker"], &paused).expect("refusal");
        assert!(refusal.contains("Worker is paused by the user"));
        assert!(refusal.contains("exclude"));
        assert_eq!(
            handoff_target_refusal(&doc, &group(), "m", &["Other"], &paused),
            None
        );
    }

    #[test]
    fn refuses_a_member_still_working_and_lets_free_members_through() {
        let doc = with_requests(vec![running("m", 0), running("w", 0)]);
        let refusal = targets_refusal(&doc, &["Worker"]).expect("refusal");
        assert!(refusal.contains("Worker still works"));
        assert!(refusal.contains("team_cancel"));
        assert!(refusal.contains("team_queue_add"));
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
}
