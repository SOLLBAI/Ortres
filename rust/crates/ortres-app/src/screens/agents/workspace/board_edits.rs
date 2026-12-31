//! What the user does to the manager's proposals (`teamWorkspaceSync.ts`).

use std::collections::HashSet;

use serde_json::Value;

use super::cards::number_cards;
use super::document::{agent, by_id, list, list_mut, some_text, text};
use super::edits::{add_tombstones, item_mut, set_updated};
use super::lock::lock_reason;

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
