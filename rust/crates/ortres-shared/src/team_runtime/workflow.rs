//! A team's workflow as a Mermaid flowchart (`workflowMermaid.ts`): written for the manager, and
//! applied when the manager draws one.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use super::mentions::USER;
use super::stamp::Stamp;
use super::state::{Agent, Edge, NO_ACTIVE_TASK, State};
use crate::js_text::js_trim;
use crate::team_workflow::{
    WorkflowAgentExport, WorkflowEdgeCondition, WorkflowEdgeExport, WorkflowEdgeKind,
    WorkflowExtractLink, delegation_managers, layout_workflow_nodes, parse_workflow_mermaid,
    plan_mermaid_workflow, workflow_to_mermaid,
};

const ROLE_COLORS: [&str; 8] = [
    "#5b8cff", "#53d69a", "#f2b84b", "#ff8a65", "#b085ff", "#40c4ff", "#ff6b7a", "#7cd6c8",
];

/// The harness new members get when an applied workflow adds them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Harness {
    pub id: String,
    pub label: String,
    pub model: String,
}

fn kind_of(name: &str) -> WorkflowEdgeKind {
    [
        WorkflowEdgeKind::Dependency,
        WorkflowEdgeKind::Result,
        WorkflowEdgeKind::Communication,
    ]
    .into_iter()
    .find(|kind| kind.as_str() == name)
    .unwrap_or(WorkflowEdgeKind::Delegation)
}

fn condition_of(name: &str) -> WorkflowEdgeCondition {
    [
        WorkflowEdgeCondition::Success,
        WorkflowEdgeCondition::Failure,
        WorkflowEdgeCondition::Approval,
    ]
    .into_iter()
    .find(|condition| condition.as_str() == name)
    .unwrap_or(WorkflowEdgeCondition::Always)
}

/// The flowchart of these members, without their prompts.
pub fn drawn(members: &[&Agent], edges: &[&Edge]) -> String {
    let agents: Vec<WorkflowAgentExport> = members
        .iter()
        .map(|member| WorkflowAgentExport {
            id: member.id.clone(),
            name: member.name.clone(),
            instructions: None,
        })
        .collect();
    let edges: Vec<WorkflowEdgeExport> = edges
        .iter()
        .map(|edge| WorkflowEdgeExport {
            source: edge.source.clone(),
            target: edge.target.clone(),
            kind: kind_of(&edge.kind),
            condition: condition_of(&edge.condition),
            max_loops: edge.max_loops,
            label: edge.label.clone(),
        })
        .collect();
    workflow_to_mermaid(&agents, &edges)
}

fn new_member(name: &str, color: usize, at: &str, id: String) -> Agent {
    let name = js_trim(name);
    let extra = json!({
        "description": "", "favorite": false, "tools": [], "mcpServers": [], "mcpTools": [],
        "integrations": [], "memory": "session", "maxDelegationDepth": 2, "worktree": "",
        "artifacts": [], "color": ROLE_COLORS[color % ROLE_COLORS.len()], "collapsed": false,
        "createdAt": at,
    });
    Agent {
        id,
        name: match name {
            "" => "New Agent".into(),
            name if name.eq_ignore_ascii_case(USER) => format!("{name} 2"),
            name => name.into(),
        },
        role: "Member".into(),
        status: "idle".into(),
        progress: json!(0),
        current_task: NO_ACTIVE_TASK.into(),
        effort: Some(String::new()),
        execution_mode: "supervised".into(),
        x: json!(0),
        y: json!(0),
        extra: extra.as_object().cloned().unwrap_or_default(),
        ..Agent::default()
    }
}

fn number(value: f64) -> Value {
    if value.fract() == 0.0 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

/// `applyMermaidWorkflow`: unknown nodes join as new members, the team's links become the code's
/// links, and the team is laid out left to right. A diagram with unreadable lines changes nothing.
pub fn apply_mermaid(
    state: &mut State,
    group_id: &str,
    parent_id: &str,
    code: &str,
    harness: Option<&Harness>,
    stamp: &mut Stamp,
) {
    let members: Vec<&Agent> = state.members(group_id).collect();
    let exported: Vec<WorkflowAgentExport> = members
        .iter()
        .map(|member| WorkflowAgentExport {
            id: member.id.clone(),
            name: member.name.clone(),
            instructions: Some(member.instructions.clone()),
        })
        .collect();
    let plan = plan_mermaid_workflow(code, &exported);
    if !plan.errors.is_empty() {
        return;
    }
    let lowest = |of: fn(&Agent) -> &Value| {
        members
            .iter()
            .filter_map(|member| of(member).as_f64())
            .reduce(f64::min)
            .unwrap_or(80.0)
    };
    let origin = (lowest(|agent| &agent.x), lowest(|agent| &agent.y));
    let mut team: HashSet<String> = members.iter().map(|member| member.id.clone()).collect();
    let mut node_to_agent: HashMap<String, String> = plan
        .matched
        .iter()
        .map(|(node, agent)| (node.clone(), agent.clone()))
        .collect();
    // The plan keeps no order of the nodes it matched, and the layout goes by it.
    let mut placed: Vec<String> = Vec::new();
    for node in parse_workflow_mermaid(code).nodes {
        if let Some(agent) = plan
            .matched
            .get(&node.id)
            .filter(|agent| !placed.contains(agent))
        {
            placed.push(agent.clone());
        }
    }
    for node in &plan.new_nodes {
        let mut agent = new_member(&node.label, team.len(), stamp.at, stamp.id());
        let harness = harness.cloned().unwrap_or_else(|| Harness {
            label: "ACP".into(),
            ..Harness::default()
        });
        agent.provider_instance_id = harness.id;
        agent.provider_label.clone_from(&harness.label);
        agent.harness = harness.label;
        agent.model = harness.model;
        agent.parent_id = Some(parent_id.into());
        agent.group_id = Some(group_id.into());
        node_to_agent.insert(node.id.clone(), agent.id.clone());
        placed.push(agent.id.clone());
        team.insert(agent.id.clone());
        state.agents.push(agent);
    }

    let mut edges: Vec<Edge> = Vec::new();
    for link in &plan.links {
        let (Some(source), Some(target)) =
            (node_to_agent.get(&link.from), node_to_agent.get(&link.to))
        else {
            continue;
        };
        if source == target {
            continue;
        }
        edges.push(Edge {
            source: source.clone(),
            target: target.clone(),
            kind: link.kind.as_str().into(),
            condition: link.condition.as_str().into(),
            max_loops: link.max_loops,
            label: link.label.clone(),
            ..Edge::default()
        });
    }
    let ends = |edge: &Edge| WorkflowExtractLink {
        from: edge.source.clone(),
        to: edge.target.clone(),
    };
    let all: Vec<WorkflowExtractLink> = edges.iter().map(ends).collect();
    let positions = layout_workflow_nodes(&placed, &all, Some((0, 0)));
    // Authority comes from the arrows: whoever delegates to a node is its manager.
    let delegations: Vec<WorkflowExtractLink> = edges
        .iter()
        .filter(|edge| edge.kind == "delegation")
        .map(ends)
        .collect();
    let managers = delegation_managers(&delegations);
    for agent in &mut state.agents {
        if let Some((x, y)) = positions.get(&agent.id) {
            agent.x = number(origin.0 + f64::from(*x));
            agent.y = number(origin.1 + f64::from(*y));
        }
        let node = node_to_agent.iter().find(|(_, id)| **id == agent.id);
        if let Some(prompt) = node.and_then(|(node, _)| plan.prompts.get(node)) {
            agent.instructions.clone_from(prompt);
        }
        if !placed.contains(&agent.id) {
            continue;
        }
        // A node nobody delegates to reports to the deputy; the deputy keeps its own place.
        if let Some(manager) = managers.get(&agent.id) {
            agent.parent_id = Some(manager.clone());
        } else if agent.id != parent_id {
            agent.parent_id = Some(parent_id.into());
        }
    }
    state
        .edges
        .retain(|edge| !(team.contains(&edge.source) && team.contains(&edge.target)));
    let mut seen = HashSet::new();
    for mut edge in edges {
        if seen.insert((edge.source.clone(), edge.target.clone(), edge.kind.clone())) {
            edge.id = stamp.id();
            state.edges.push(edge);
        }
    }
    state.updated_at = stamp.at.into();
}
