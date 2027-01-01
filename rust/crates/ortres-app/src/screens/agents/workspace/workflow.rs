//! The workflow of a team: its links, and its Mermaid code (`workflowScope.ts`, `workflowEdits.ts`,
//! `workflowDraft.ts`, `workflowMermaid.ts`, `workflowValidation.ts`).

use std::collections::{HashMap, HashSet};

use ortres_shared::team_workflow::workflow_extract::{
    WorkflowValidationAgent, WorkflowValidationEdge,
};
use ortres_shared::team_workflow::{
    MermaidWorkflowPlan, WorkflowAgentExport, WorkflowEdgeCondition, WorkflowEdgeExport,
    WorkflowEdgeKind, WorkflowExtractLink, WorkflowIssue, delegation_managers,
    layout_workflow_nodes, plan_mermaid_workflow, validate_workflow, workflow_to_mermaid,
};
use serde_json::{Value, json};

use super::Conversation;
use super::document::{self as document, list, list_mut, number, some_text, text};
use super::edits::{add_tombstones, new_edge, set_updated};
use super::form::{ROLE_COLORS, create_agent};
use super::lock::lock_reason;
use super::providers::Provider;

/// `scopeWorkflowToConversation`: the members of a team, or an agent with all it leads.
pub fn agents_in<'a>(doc: &'a Value, conversation: &Conversation) -> Vec<&'a Value> {
    match conversation {
        Conversation::Team(id) => document::members(doc, id),
        Conversation::Agent(id) => {
            let mut inside = HashSet::from([id.as_str()]);
            loop {
                let before = inside.len();
                for agent in list(doc, "agents") {
                    if some_text(agent, "parentId").is_some_and(|id| inside.contains(id)) {
                        inside.insert(text(agent, "id"));
                    }
                }
                if inside.len() == before {
                    break;
                }
            }
            list(doc, "agents")
                .iter()
                .filter(|agent| inside.contains(text(agent, "id")))
                .collect()
        }
    }
}

/// The links with both ends in `agents`.
pub fn links_of<'a>(doc: &'a Value, agents: &[&Value]) -> Vec<&'a Value> {
    let ids: HashSet<&str> = agents.iter().map(|agent| text(agent, "id")).collect();
    list(doc, "edges")
        .iter()
        .filter(|edge| ids.contains(text(edge, "source")) && ids.contains(text(edge, "target")))
        .collect()
}

fn is_locked(doc: &Value, source: &str, target: &str) -> bool {
    [source, target]
        .into_iter()
        .find_map(|id| some_text(document::agent(doc, id)?, "groupId"))
        .is_some_and(|team| lock_reason(doc, team).is_some())
}

/// `addWorkflowEdgeToState`, with a delegation link.
pub fn connect(doc: &mut Value, id: &str, source: &str, target: &str) {
    let known = list(doc, "edges").iter().any(|edge| {
        text(edge, "source") == source
            && text(edge, "target") == target
            && text(edge, "kind") == "delegation"
    });
    if source == target || known || is_locked(doc, source, target) {
        return;
    }
    let mut edge = new_edge(source, target, "delegation", "always");
    edge["id"] = json!(id);
    if let Some(edges) = list_mut(doc, "edges") {
        edges.push(edge);
    }
    set_updated(doc);
}

/// `removeWorkflowEdgeFromState`
pub fn disconnect(doc: &mut Value, id: &str) {
    let Some(edge) = document::by_id(list(doc, "edges"), id) else {
        return;
    };
    if is_locked(doc, text(edge, "source"), text(edge, "target")) {
        return;
    }
    if let Some(edges) = list_mut(doc, "edges") {
        edges.retain(|edge| text(edge, "id") != id);
    }
    add_tombstones(doc, "edges", &[id.to_owned()]);
    set_updated(doc);
}

/// `unlinkWorkflowSelection`: takes away the links of the team that touch a selected member.
pub fn unlink(doc: &mut Value, team: &str, selected: &HashSet<String>) {
    let ids = team_ids(doc, team);
    if !ids.iter().any(|id| selected.contains(id)) || lock_reason(doc, team).is_some() {
        return;
    }
    if let Some(edges) = list_mut(doc, "edges") {
        edges.retain(|edge| {
            let (source, target) = (text(edge, "source"), text(edge, "target"));
            let touched = selected.contains(source) || selected.contains(target);
            !(touched && ids.contains(source) && ids.contains(target))
        });
    }
    set_updated(doc);
}

fn team_ids(doc: &Value, team: &str) -> HashSet<String> {
    document::members(doc, team)
        .into_iter()
        .map(|member| text(member, "id").to_owned())
        .collect()
}

/// A team's members and links as they were when the designer opened.
#[derive(Clone, Debug)]
pub struct Snapshot {
    team: String,
    agents: Vec<Value>,
    links: Vec<Value>,
}

pub fn snapshot(doc: &Value, team: &str) -> Snapshot {
    let agents = document::members(doc, team);
    Snapshot {
        team: team.to_owned(),
        links: links_of(doc, &agents).into_iter().cloned().collect(),
        agents: agents.into_iter().cloned().collect(),
    }
}

impl Snapshot {
    /// What the designer can change: who is in the team, where they sit, how they are linked.
    fn shape(&self) -> Value {
        json!([
            self.agents
                .iter()
                .map(|agent| json!([
                    agent["id"],
                    agent["name"],
                    agent["role"],
                    agent["parentId"],
                    number(agent, "x").round(),
                    number(agent, "y").round(),
                ]))
                .collect::<Vec<_>>(),
            self.links
                .iter()
                .map(|link| json!([
                    link["id"],
                    link["source"],
                    link["target"],
                    link["kind"],
                    link["condition"],
                    link["maxLoops"],
                ]))
                .collect::<Vec<_>>(),
        ])
    }

    pub fn is_changed(&self, doc: &Value) -> bool {
        self.shape() != snapshot(doc, &self.team).shape()
    }

    /// `restoreWorkflow`: members keep what happened to them meanwhile.
    pub fn restore(&self, doc: &mut Value) {
        if lock_reason(doc, &self.team).is_some() {
            return;
        }
        let now = snapshot(doc, &self.team);
        let added: HashSet<&str> = now
            .agents
            .iter()
            .map(|agent| text(agent, "id"))
            .filter(|id| document::by_id(&self.agents, id).is_none())
            .collect();
        if let Some(agents) = list_mut(doc, "agents") {
            agents.retain(|agent| !added.contains(text(agent, "id")));
            for agent in agents {
                let Some(old) = document::by_id(&self.agents, text(agent, "id")) else {
                    continue;
                };
                for key in ["name", "role", "parentId", "x", "y"] {
                    agent[key] = old[key].clone();
                }
            }
        }
        if let Some(edges) = list_mut(doc, "edges") {
            edges.retain(|edge| document::by_id(&now.links, text(edge, "id")).is_none());
            edges.extend(self.links.iter().cloned());
        }
        if let Some(gone) = doc
            .get_mut("tombstones")
            .and_then(|it| list_mut(it, "edges"))
        {
            gone.retain(|id| {
                id.as_str()
                    .is_none_or(|id| document::by_id(&self.links, id).is_none())
            });
        }
        set_updated(doc);
    }
}

fn exported(agents: &[&Value]) -> Vec<WorkflowAgentExport> {
    agents
        .iter()
        .map(|agent| WorkflowAgentExport {
            id: text(agent, "id").to_owned(),
            name: text(agent, "name").to_owned(),
            instructions: some_text(agent, "instructions").map(str::to_owned),
        })
        .collect()
}

fn max_loops(edge: &Value) -> Option<i64> {
    edge.get("maxLoops").and_then(Value::as_i64)
}

/// The Mermaid code of a team.
pub fn to_mermaid(doc: &Value, team: &str) -> String {
    let members = document::members(doc, team);
    let links: Vec<WorkflowEdgeExport> = links_of(doc, &members)
        .into_iter()
        .map(|edge| WorkflowEdgeExport {
            source: text(edge, "source").to_owned(),
            target: text(edge, "target").to_owned(),
            kind: match text(edge, "kind") {
                "dependency" => WorkflowEdgeKind::Dependency,
                "communication" => WorkflowEdgeKind::Communication,
                "result" => WorkflowEdgeKind::Result,
                _ => WorkflowEdgeKind::Delegation,
            },
            condition: match text(edge, "condition") {
                "success" => WorkflowEdgeCondition::Success,
                "failure" => WorkflowEdgeCondition::Failure,
                "approval" => WorkflowEdgeCondition::Approval,
                _ => WorkflowEdgeCondition::Always,
            },
            max_loops: max_loops(edge),
            label: some_text(edge, "label").map(str::to_owned),
        })
        .collect();
    workflow_to_mermaid(&exported(&members), &links)
}

pub fn plan(doc: &Value, team: &str, code: &str) -> MermaidWorkflowPlan {
    plan_mermaid_workflow(code, &exported(&document::members(doc, team)))
}

/// `applyMermaidWorkflow`: unknown nodes join as members, the links are those of the code, and
/// the team is laid out from left to right. Code with a line that cannot be read changes nothing.
pub fn apply_mermaid(doc: &mut Value, team: &str, code: &str, provider: Option<&Provider>) {
    if lock_reason(doc, team).is_some() {
        return;
    }
    let plan = plan(doc, team, code);
    if !plan.errors.is_empty() {
        return;
    }
    let Some(manager) = document::group(doc, team).map(|group| json!(document::manager_id(group)))
    else {
        return;
    };
    let members = document::members(doc, team);
    let mut agent_of: HashMap<String, String> = plan.matched.clone().into_iter().collect();
    let label = provider.map_or("ACP", |provider| provider.label.as_str());
    let created: Vec<Value> = plan
        .new_nodes
        .iter()
        .enumerate()
        .map(|(index, node)| {
            let agent = create_agent(&json!({
                "name": node.label,
                "role": "Member",
                "providerInstanceId": provider.map_or("", |provider| provider.id.as_str()),
                "providerLabel": label,
                "model": super::form::first_model(provider),
                "harness": label,
                "parentId": manager,
                "groupId": team,
                "color": ROLE_COLORS[(members.len() + index) % ROLE_COLORS.len()],
            }));
            agent_of.insert(node.id.clone(), text(&agent, "id").to_owned());
            agent
        })
        .collect();

    let mut seen = HashSet::new();
    let mut links = Vec::new();
    let mut delegations = Vec::new();
    for link in &plan.links {
        let (Some(from), Some(to)) = (agent_of.get(&link.from), agent_of.get(&link.to)) else {
            continue;
        };
        if from == to || !seen.insert((from, to, link.kind)) {
            continue;
        }
        let mut edge = new_edge(from, to, link.kind.as_str(), link.condition.as_str());
        if let Some(most) = link.max_loops {
            edge["maxLoops"] = json!(most);
        }
        if let Some(words) = &link.label {
            edge["label"] = json!(words);
        }
        links.push(edge);
        if link.kind == WorkflowEdgeKind::Delegation {
            delegations.push(WorkflowExtractLink {
                from: from.clone(),
                to: to.clone(),
            });
        }
    }

    // Matched members first, in the order of the team, then the new ones.
    let placed: Vec<String> = members
        .iter()
        .chain(created.iter().collect::<Vec<_>>().iter())
        .map(|agent| text(agent, "id").to_owned())
        .filter(|id| agent_of.values().any(|placed| placed == id))
        .collect();
    let lowest = |key: &str| {
        members
            .iter()
            .map(|agent| number(agent, key))
            .reduce(f64::min)
            .map_or(80, |place| place as i32)
    };
    let ends: Vec<WorkflowExtractLink> = links
        .iter()
        .map(|edge| WorkflowExtractLink {
            from: text(edge, "source").to_owned(),
            to: text(edge, "target").to_owned(),
        })
        .collect();
    let places = layout_workflow_nodes(&placed, &ends, Some((lowest("x"), lowest("y"))));
    let prompts: HashMap<&String, &String> = plan
        .prompts
        .iter()
        .filter_map(|(node, prompt)| Some((agent_of.get(node)?, prompt)))
        .collect();
    // Who delegates to a node is its manager, whatever either side is called.
    let managers = delegation_managers(&delegations);
    let mut inside = team_ids(doc, team);
    inside.extend(created.iter().map(|agent| text(agent, "id").to_owned()));

    if let Some(agents) = list_mut(doc, "agents") {
        agents.extend(created);
        for agent in agents {
            let id = text(agent, "id").to_owned();
            if let Some(prompt) = prompts.get(&id) {
                agent["instructions"] = json!(prompt);
            }
            let Some((x, y)) = places.get(&id) else {
                continue;
            };
            agent["x"] = json!(x);
            agent["y"] = json!(y);
            if let Some(leader) = managers.get(&id) {
                agent["parentId"] = json!(leader);
            } else if manager.as_str() != Some(&id) {
                agent["parentId"] = manager.clone();
            }
        }
    }
    if let Some(edges) = list_mut(doc, "edges") {
        edges.retain(|edge| {
            !(inside.contains(text(edge, "source")) && inside.contains(text(edge, "target")))
        });
        edges.extend(links);
    }
    set_updated(doc);
}

/// What is wrong with the workflow of a team.
pub fn check(doc: &Value, team: &str) -> Vec<WorkflowIssue> {
    let members = document::members(doc, team);
    let agents: Vec<WorkflowValidationAgent> = members
        .iter()
        .map(|agent| WorkflowValidationAgent {
            id: text(agent, "id").to_owned(),
            parent_id: some_text(agent, "parentId").map(str::to_owned),
            provider_instance_id: text(agent, "providerInstanceId").to_owned(),
            harness: text(agent, "harness").to_owned(),
        })
        .collect();
    let links: Vec<WorkflowValidationEdge> = links_of(doc, &members)
        .into_iter()
        .map(|edge| WorkflowValidationEdge {
            source: text(edge, "source").to_owned(),
            target: text(edge, "target").to_owned(),
            kind: some_text(edge, "kind").map(str::to_owned),
            max_loops: max_loops(edge),
        })
        .collect();
    let manager = document::group(doc, team).and_then(document::manager_id);
    validate_workflow(&agents, &links, manager, None)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use core::prelude::v1::test;

    use super::*;
    use crate::screens::agents::recorded;

    const TEAM: &str = "team-shop";

    /// The recorded team when nobody works, so its workflow may change.
    fn resting() -> Value {
        let mut doc = recorded()["workspace"].clone();
        for agent in doc["agents"].as_array_mut().unwrap() {
            agent["status"] = json!("idle");
        }
        doc["tasks"] = json!([]);
        doc["groupRequests"] = json!([]);
        doc
    }

    #[test]
    fn a_working_team_keeps_its_links() {
        let mut doc = recorded()["workspace"].clone();
        let before = doc.clone();
        connect(&mut doc, "new", "leo", "ada");
        disconnect(&mut doc, "e1");
        apply_mermaid(&mut doc, TEAM, "flowchart LR\n A[Mia] --> B[New]", None);
        assert_eq!(doc, before);
    }

    #[test]
    fn a_link_is_made_once_and_taken_away() {
        let mut doc = resting();
        connect(&mut doc, "new", "leo", "ada");
        connect(&mut doc, "again", "leo", "ada");
        assert_eq!(list(&doc, "edges").len(), 6);
        disconnect(&mut doc, "new");
        assert_eq!(list(&doc, "edges").len(), 5);
        assert_eq!(doc["tombstones"]["edges"], json!(["new"]));
    }

    #[test]
    fn its_own_code_changes_no_link_of_a_team() {
        let mut doc = resting();
        let ends = |doc: &Value| -> Vec<(String, String, String)> {
            list(doc, "edges")
                .iter()
                .map(|edge| {
                    let part = |key| text(edge, key).to_owned();
                    (part("source"), part("target"), part("kind"))
                })
                .collect()
        };
        let before = ends(&doc);
        let code = to_mermaid(&doc, TEAM);
        apply_mermaid(&mut doc, TEAM, &code, None);
        assert_eq!(ends(&doc), before);
        assert_eq!(document::members(&doc, TEAM).len(), 4);
    }

    #[test]
    fn a_new_node_joins_and_cancel_takes_it_out() {
        let mut doc = resting();
        let opened = snapshot(&doc, TEAM);
        let code = format!(
            "{}\n  new[\"Zoe\"]\n  leo -->|delegates| new",
            to_mermaid(&doc, TEAM)
        );
        apply_mermaid(&mut doc, TEAM, &code, None);
        let members = document::members(&doc, TEAM);
        let zoe = members.last().unwrap();
        assert_eq!(zoe["name"], "Zoe");
        assert_eq!(zoe["parentId"], "leo");
        assert!(opened.is_changed(&doc));
        opened.restore(&mut doc);
        assert!(!opened.is_changed(&doc));
    }
}
