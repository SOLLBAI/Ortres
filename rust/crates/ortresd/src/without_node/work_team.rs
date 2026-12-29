//! `workflowWriteRefusal` of apps/server/src/team/teamLiveWork.ts.

use std::collections::HashSet;

use serde_json::Value;

use crate::team_document::live_work::{is_live_shell, members_to_check, without_member};
use crate::team_document::workflow_proposal::team_workflow_lock_reason;
use crate::team_document::{
    TeamDocument, TeamDocumentAgent, TeamDocumentEdge, manager_id_of, parse_team_document,
};

/// Why the workflow of a team that still works may not change from `stored` to `next`. Who works
/// is read from the stored document and from its members' threads.
pub async fn workflow_write_refusal<F>(
    stored: &str,
    next: &str,
    shell_of: impl Fn(String) -> F,
) -> Option<String>
where
    F: Future<Output = Option<Value>>,
{
    let stored = parse_team_document(Some(stored))?;
    let next = parse_team_document(Some(next))?;
    for group_id in changed_groups(&stored, &next) {
        let manager = self_applied_manager(&stored, &next, group_id);
        let own_thread = manager.and_then(|manager| manager.thread_id.as_deref());
        let mut live = HashSet::new();
        for (member, thread_id) in
            members_to_check(&stored, group_id, own_thread.unwrap_or_default())
        {
            let shell = shell_of(thread_id.to_owned()).await;
            if shell.as_ref().is_some_and(is_live_shell) {
                live.insert(member.id.clone());
            }
        }
        let reason = match manager {
            Some(manager) => {
                let others = without_member(&stored, &manager.id);
                team_workflow_lock_reason(&others, group_id, &live)
            }
            None => team_workflow_lock_reason(&stored, group_id, &live),
        };
        if reason.is_some() {
            return reason;
        }
    }
    None
}

fn member_key(member: &TeamDocumentAgent) -> String {
    let parent = member.parent_id.as_deref().unwrap_or_default();
    // Adding zero makes one zero of the two.
    let (x, y) = (member.x + 0.0, member.y + 0.0);
    [
        member.id.as_str(),
        parent,
        &x.to_string(),
        &y.to_string(),
        &member.instructions,
    ]
    .join("\u{1}")
}

fn edge_key(edge: &TeamDocumentEdge) -> String {
    let loops = edge.max_loops.map(|loops| loops.to_string());
    [
        edge.source.as_str(),
        &edge.target,
        edge.kind.as_str(),
        edge.condition.as_str(),
        loops.as_deref().unwrap_or_default(),
    ]
    .join("\u{1}")
}

fn sorted(keys: impl Iterator<Item = String>) -> Vec<String> {
    let mut keys: Vec<String> = keys.collect();
    keys.sort_unstable();
    keys
}

fn edges_within(doc: &TeamDocument, group_id: &str) -> Vec<String> {
    let members: HashSet<&str> = (doc.agents.iter())
        .filter(|agent| agent.group_id.as_deref() == Some(group_id))
        .map(|agent| agent.id.as_str())
        .collect();
    let inside = |edge: &&TeamDocumentEdge| {
        members.contains(edge.source.as_str()) && members.contains(edge.target.as_str())
    };
    sorted(doc.edges.iter().filter(inside).map(edge_key))
}

/// `changedWorkflowGroupIds`.
fn changed_groups<'a>(previous: &'a TeamDocument, next: &'a TeamDocument) -> Vec<&'a str> {
    let known: HashSet<&str> = previous.agents.iter().map(|one| one.id.as_str()).collect();
    let mut seen = HashSet::new();
    let groups = previous.groups.iter().chain(&next.groups);
    let mut group_ids: Vec<&str> = groups.map(|group| group.id.as_str()).collect();
    group_ids.retain(|group_id| seen.insert(*group_id));
    group_ids.retain(|group_id| {
        // A member added after the last save is not a workflow edit: its links would be.
        let members = |doc: &TeamDocument| {
            sorted(
                (doc.agents.iter())
                    .filter(|agent| {
                        agent.group_id.as_deref() == Some(*group_id)
                            && known.contains(agent.id.as_str())
                    })
                    .map(member_key),
            )
        };
        members(previous) != members(next)
            || edges_within(previous, group_id) != edges_within(next, group_id)
    });
    group_ids
}

fn records<'a>(doc: &'a TeamDocument, group_id: &str) -> impl Iterator<Item = &'a Value> {
    let list = doc.messages.as_ref().and_then(|all| all.get(group_id));
    let list = list.and_then(Value::as_array);
    list.into_iter().flatten().filter(|item| item.is_object())
}

/// `selfAppliedManager`: the manager whose finished turn this save carries, with the workflow its
/// answer drew. The stored copy still shows that turn, which must not lock out its own workflow.
fn self_applied_manager<'a>(
    stored: &'a TeamDocument,
    next: &TeamDocument,
    group_id: &str,
) -> Option<&'a TeamDocumentAgent> {
    let group = next.groups.iter().find(|group| group.id == group_id)?;
    let manager_id = manager_id_of(group)?;
    let answer = records(next, group_id).find(|message| {
        message["workflowApplied"] == true
            && message["senderId"] == manager_id.as_str()
            && !records(stored, group_id).any(|known| known["id"] == message["id"])
    })?;
    let requests = next.extra.get("groupRequests").and_then(Value::as_array);
    let still_running = requests.into_iter().flatten().any(|request| {
        request["agentId"] == manager_id.as_str()
            && request["messageId"] == answer["requestId"]
            && request["status"] == "running"
    });
    if still_running {
        return None;
    }
    stored.agents.iter().find(|agent| agent.id == manager_id)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "work_team_tests.rs"]
mod tests;
