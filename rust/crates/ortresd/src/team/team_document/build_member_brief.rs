#![allow(dead_code)]
//! Port of `apps/server/src/team/teamDocument.ts` lines 304–631 (part 2 of 4).

use std::collections::{HashMap, HashSet};

use ortres_shared::js_text::{is_js_space, js_trim};
use ortres_shared::team_planning::{
    TaskPlanIssue, TaskPlanIssueCode, TaskPlanItem, TeamEdgeKind, ValidateTaskPlanInput,
    validate_task_plan,
};
use ortres_shared::team_workflow::workflow_extract::{
    WorkflowLink, WorkflowValidationAgent, WorkflowValidationEdge, delegation_managers,
    layout_workflow_nodes, validate_workflow,
};
use ortres_shared::team_workflow::{
    WorkflowAgentExport, WorkflowEdgeKind, parse_workflow_mermaid, plan_mermaid_workflow,
};
use serde_json::{Map, Value, json};

use super::{
    TeamDocument, TeamDocumentEdge, TeamDocumentGroup, TeamDocumentTask, TeamProposal,
    TeamWorkflowProposalAgent, allowed_contacts_of, brief_edge, brief_member, issue_code_label,
    manager_id_of, members_of,
};

/// A member's own picture: itself, its tasks, and whom it may work with.
pub fn build_member_brief(
    doc: &TeamDocument,
    group: &TeamDocumentGroup,
    member_id: &str,
) -> Option<Value> {
    let member = doc.agents.iter().find(|agent| agent.id == member_id)?;
    let contacts = allowed_contacts_of(doc, group, &member.id);
    let contact_set: HashSet<&str> = contacts.iter().map(String::as_str).collect();

    let mut team = Map::new();
    team.insert("id".into(), json!(group.id));
    team.insert("name".into(), json!(group.name));
    if let Some(description) = &group.description {
        team.insert("description".into(), json!(description));
    }
    team.insert(
        "ownerIsUser".into(),
        json!(group.owner_is_user == Some(true)),
    );
    team.insert(
        "managerId".into(),
        json!(manager_id_of(group).unwrap_or_default()),
    );

    let mut own = Map::new();
    own.insert("id".into(), json!(member.id));
    own.insert("name".into(), json!(member.name));
    own.insert("role".into(), json!(member.role));
    if let Some(specialization) = &member.specialization {
        own.insert("specialization".into(), json!(specialization));
    }
    own.insert("skills".into(), json!(member.skills));
    own.insert("status".into(), json!(member.status));
    if !member.current_task.is_empty() {
        own.insert("currentTask".into(), json!(member.current_task));
    }
    if member.progress != 0.0 {
        own.insert("progress".into(), json!(member.progress));
    }
    if !member.instructions.is_empty() {
        own.insert("instructions".into(), json!(member.instructions));
    }

    let contact_rows: Vec<Value> = doc
        .agents
        .iter()
        .filter(|agent| {
            agent.group_id.as_deref() == Some(group.id.as_str())
                && contact_set.contains(agent.id.as_str())
        })
        .map(|agent| json!({ "id": agent.id, "name": agent.name, "role": agent.role }))
        .collect();
    let tasks: Vec<Value> = doc
        .tasks
        .iter()
        .filter(|task| task.agent_id == member.id)
        .map(|task| {
            let mut row = Map::new();
            row.insert("id".into(), json!(task.id));
            row.insert("title".into(), json!(task.title));
            row.insert("status".into(), json!(task.status));
            row.insert("assigneeId".into(), json!(task.agent_id));
            if let Some(card) = task.card {
                row.insert("card".into(), json!(card));
            }
            if let Some(parent_todo_id) = &task.parent_todo_id {
                row.insert("parentTodoId".into(), json!(parent_todo_id));
            }
            Value::Object(row)
        })
        .collect();
    let allowed: Map<String, Value> = Map::from_iter([(member.id.clone(), json!(contacts))]);
    Some(json!({
        "team": team,
        "member": own,
        "allowedContacts": allowed,
        "contacts": contact_rows,
        "tasks": tasks,
    }))
}

/// A short deterministic id, so retrying the same plan or workflow creates nothing twice.
pub(super) fn stable_id(prefix: &str, parts: &[&str]) -> String {
    let text = parts.join("\u{1}");
    let mut hash: u32 = 0x811c_9dc5;
    for unit in text.encode_utf16() {
        hash ^= u32::from(unit);
        hash = hash.wrapping_mul(0x0100_0193);
    }
    let mut digits = Vec::new();
    loop {
        digits.push(char::from_digit(hash % 36, 36).unwrap_or('0'));
        hash /= 36;
        if hash == 0 {
            break;
        }
    }
    let encoded: String = digits.iter().rev().collect();
    format!("{prefix}:{encoded}")
}

fn task_signature(team_id: &str, goal: &str, plan: &[TaskPlanItem]) -> String {
    let rows: Vec<String> = plan
        .iter()
        .map(|task| format!("{}\u{2}{}\u{2}{}", task.key, task.title, task.assignee_id))
        .collect();
    let mut parts = vec![team_id, js_trim(goal)];
    parts.extend(rows.iter().map(String::as_str));
    stable_id("plan", &parts)
}

pub(super) fn workflow_signature(team_id: &str, source: &str) -> String {
    let collapsed = source
        .split(is_js_space)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    stable_id("workflow", &[team_id, &collapsed])
}

#[derive(Debug, Clone)]
pub struct PlannedTasks {
    pub ok: bool,
    pub issues: Vec<TaskPlanIssue>,
    pub tasks: Vec<TeamDocumentTask>,
    pub summary: String,
    pub signature: String,
}

impl PlannedTasks {
    fn rejected(issues: Vec<TaskPlanIssue>) -> Self {
        Self {
            ok: false,
            issues,
            tasks: Vec::new(),
            summary: String::new(),
            signature: String::new(),
        }
    }
}

pub struct PlanTasksInput<'a> {
    pub doc: &'a TeamDocument,
    pub group: &'a TeamDocumentGroup,
    pub caller_member_id: &'a str,
    pub goal: &'a str,
    pub plan: &'a [TaskPlanItem],
    pub at: &'a str,
}

pub fn plan_tasks(input: &PlanTasksInput<'_>) -> PlannedTasks {
    let members = members_of(input.doc, &input.group.id);
    let Some(manager_id) = manager_id_of(input.group) else {
        return PlannedTasks::rejected(vec![TaskPlanIssue {
            code: TaskPlanIssueCode::MissingAssignee,
            message: "This team has no manager, so no plan can be assigned.".to_string(),
            task_key: None,
        }]);
    };
    let validation = validate_task_plan(ValidateTaskPlanInput {
        plan: input.plan.to_vec(),
        members: members.iter().map(brief_member).collect(),
        edges: input.doc.edges.iter().map(brief_edge).collect(),
        manager_id: manager_id.clone(),
        caller_member_id: Some(input.caller_member_id.to_string()),
        max_delegation_depth: input.group.max_delegation_depth.unwrap_or(3),
    });
    if !validation.ok {
        return PlannedTasks::rejected(validation.issues);
    }

    let signature = task_signature(&input.group.id, input.goal, input.plan);
    let by_key: HashMap<&str, String> = input
        .plan
        .iter()
        .map(|item| {
            let key = js_trim(&item.key);
            (
                key,
                stable_id("team-task", &[&input.group.id, &signature, key]),
            )
        })
        .collect();
    let known: HashSet<&str> = input
        .doc
        .tasks
        .iter()
        .map(|task| task.id.as_str())
        .collect();
    let mut tasks = Vec::new();
    for item in input.plan {
        let Some(id) = by_key.get(js_trim(&item.key)) else {
            continue;
        };
        if known.contains(id.as_str()) {
            continue;
        }
        tasks.push(TeamDocumentTask {
            id: id.clone(),
            agent_id: item.assignee_id.clone(),
            title: item.title.clone(),
            description: item.description.clone(),
            status: "queued".to_string(),
            progress: 0.0,
            started_at: input.at.to_string(),
            finished_at: None,
            result: String::new(),
            assigned_by: Some(manager_id.clone()),
            depth: Some(0),
            parent_task_id: None,
            depends_on: Some(
                item.depends_on
                    .iter()
                    .flatten()
                    .map(|dependency| {
                        by_key
                            .get(dependency.as_str())
                            .unwrap_or(dependency)
                            .clone()
                    })
                    .collect(),
            ),
            expected_output: item.expected_output.clone(),
            parent_todo_id: item.parent_todo_id.clone(),
            card: None,
            returned: None,
            takeover: None,
            queue: None,
        });
    }
    let summary = if tasks.is_empty() {
        "That plan is already on the team's task list.".to_string()
    } else {
        let plural = if tasks.len() == 1 { "" } else { "s" };
        let mut lines = vec![format!("{} task{plural} created:", tasks.len())];
        lines.extend(input.plan.iter().map(|item| {
            let name = members
                .iter()
                .find(|member| member.id == item.assignee_id)
                .map_or(item.assignee_id.as_str(), |member| member.name.as_str());
            format!("- {} -> {name}", item.title)
        }));
        lines.join("\n")
    };
    PlannedTasks {
        ok: true,
        issues: Vec::new(),
        tasks,
        summary,
        signature,
    }
}

pub fn add_tasks_to_document(
    doc: &TeamDocument,
    tasks: &[TeamDocumentTask],
    at: &str,
) -> TeamDocument {
    let mut next = doc.clone();
    if tasks.is_empty() {
        return next;
    }
    let known: HashSet<&str> = doc.tasks.iter().map(|task| task.id.as_str()).collect();
    next.tasks.extend(
        tasks
            .iter()
            .filter(|task| !known.contains(task.id.as_str()))
            .cloned(),
    );
    next.updated_at = at.to_string();
    next
}

fn proposal_signature(proposal: &TeamProposal) -> &str {
    match proposal {
        TeamProposal::Tasks { signature, .. } | TeamProposal::Workflow { signature, .. } => {
            signature
        }
    }
}

/// Returns the document and whether the proposal was already on it.
pub fn upsert_proposal(
    doc: &TeamDocument,
    proposal: TeamProposal,
    at: &str,
) -> (TeamDocument, bool) {
    let mut next = doc.clone();
    let existing = doc
        .proposals
        .iter()
        .flatten()
        .any(|candidate| proposal_signature(candidate) == proposal_signature(&proposal));
    if existing {
        return (next, true);
    }
    next.proposals.get_or_insert_with(Vec::new).push(proposal);
    next.updated_at = at.to_string();
    (next, false)
}

#[derive(Debug, Clone)]
pub struct WorkflowPreview {
    pub ok: bool,
    /// Parse errors, unknown nodes and an uncapped loop block the apply.
    pub issues: Vec<String>,
    /// Design-time warnings the canvas also shows; they do not block.
    pub warnings: Vec<String>,
    pub edges: Vec<TeamDocumentEdge>,
    pub agents: Vec<TeamWorkflowProposalAgent>,
    pub mermaid: String,
}

fn team_edge_kind(kind: WorkflowEdgeKind) -> TeamEdgeKind {
    match kind {
        WorkflowEdgeKind::Delegation => TeamEdgeKind::Delegation,
        WorkflowEdgeKind::Dependency => TeamEdgeKind::Dependency,
        WorkflowEdgeKind::Communication => TeamEdgeKind::Communication,
        WorkflowEdgeKind::Result => TeamEdgeKind::Result,
    }
}

pub fn preview_workflow(
    doc: &TeamDocument,
    group: &TeamDocumentGroup,
    source: &str,
) -> WorkflowPreview {
    let members = members_of(doc, &group.id);
    let manager_id = manager_id_of(group);
    let exports: Vec<WorkflowAgentExport> = members
        .iter()
        .map(|member| WorkflowAgentExport {
            id: member.id.clone(),
            name: member.name.clone(),
            instructions: Some(member.instructions.clone()),
        })
        .collect();
    let plan = plan_mermaid_workflow(source, &exports);
    let mut issues = plan.errors.clone();
    if !plan.new_nodes.is_empty() {
        let labels: Vec<&str> = plan
            .new_nodes
            .iter()
            .map(|node| node.label.as_str())
            .collect();
        issues.push(format!(
            "Unknown members: {}. Add new members in the team first.",
            labels.join(", ")
        ));
    }
    let mut seen = HashSet::new();
    let mut edges: Vec<TeamDocumentEdge> = Vec::new();
    for link in &plan.links {
        let ends = (plan.matched.get(&link.from), plan.matched.get(&link.to));
        let (Some(from), Some(to)) = ends else {
            issues.push(format!(
                "Link {} -> {} does not join two team members.",
                link.from, link.to
            ));
            continue;
        };
        if from == to {
            issues.push(format!(
                "Link {} -> {} does not join two team members.",
                link.from, link.to
            ));
            continue;
        }
        let kind = link.kind.as_str();
        if seen.insert(format!("{from}>{to}>{kind}")) {
            edges.push(TeamDocumentEdge {
                id: stable_id("team-edge", &[&group.id, from, to, kind]),
                source: from.clone(),
                target: to.clone(),
                kind: team_edge_kind(link.kind),
                condition: link.condition,
                max_loops: link.max_loops.and_then(|loops| u64::try_from(loops).ok()),
                label: link.label.clone(),
            });
        }
    }
    let delegations: Vec<WorkflowLink> = edges
        .iter()
        .filter(|edge| edge.kind == TeamEdgeKind::Delegation)
        .map(|edge| WorkflowLink {
            from: edge.source.clone(),
            to: edge.target.clone(),
        })
        .collect();
    let manager_of = delegation_managers(&delegations);
    // The plan's maps lose node order, which placement follows.
    let mut prompt_of = HashMap::new();
    let mut placed_ids: Vec<String> = Vec::new();
    for node in parse_workflow_mermaid(source).nodes {
        let Some(agent_id) = plan.matched.get(&node.id) else {
            continue;
        };
        if let Some(prompt) = plan.prompts.get(&node.id) {
            prompt_of.insert(agent_id.clone(), prompt.clone());
        }
        if !placed_ids.contains(agent_id) {
            placed_ids.push(agent_id.clone());
        }
    }
    let lowest = |values: Vec<f64>| values.into_iter().reduce(f64::min).unwrap_or(80.0);
    let origin_x = lowest(members.iter().map(|member| member.x).collect());
    let origin_y = lowest(members.iter().map(|member| member.y).collect());
    let links: Vec<WorkflowLink> = edges
        .iter()
        .map(|edge| WorkflowLink {
            from: edge.source.clone(),
            to: edge.target.clone(),
        })
        .collect();
    let positions = layout_workflow_nodes(&placed_ids, &links, Some((0, 0)));
    let agents: Vec<TeamWorkflowProposalAgent> = members
        .iter()
        .filter(|member| placed_ids.contains(&member.id))
        .map(|member| {
            let parent_id = manager_of.get(&member.id).cloned().or_else(|| {
                if manager_id.as_ref() == Some(&member.id) {
                    member.parent_id.clone()
                } else {
                    manager_id.clone()
                }
            });
            let (x, y) = positions
                .get(&member.id)
                .map_or((member.x, member.y), |(x, y)| {
                    (origin_x + f64::from(*x), origin_y + f64::from(*y))
                });
            TeamWorkflowProposalAgent {
                id: member.id.clone(),
                parent_id,
                instructions: prompt_of.get(&member.id).cloned(),
                x,
                y,
            }
        })
        .collect();

    // Existing design-time checks, run on the graph the code would create.
    let parent_by_id: HashMap<&str, Option<&String>> = agents
        .iter()
        .map(|agent| (agent.id.as_str(), agent.parent_id.as_ref()))
        .collect();
    let warnings: Vec<String> = validate_workflow(
        &members
            .iter()
            .map(|member| WorkflowValidationAgent {
                id: member.id.clone(),
                parent_id: parent_by_id
                    .get(member.id.as_str())
                    .copied()
                    .flatten()
                    .or(member.parent_id.as_ref())
                    .cloned(),
                provider_instance_id: member.provider_instance_id.clone(),
                harness: member.harness.clone(),
            })
            .collect::<Vec<_>>(),
        &edges
            .iter()
            .map(|edge| WorkflowValidationEdge {
                source: edge.source.clone(),
                target: edge.target.clone(),
                kind: Some(edge.kind.as_str().to_string()),
                max_loops: edge.max_loops.and_then(|loops| i64::try_from(loops).ok()),
            })
            .collect::<Vec<_>>(),
        manager_id.as_deref(),
        None,
    )
    .iter()
    .map(|issue| {
        let names: Vec<&str> = issue
            .agent_ids
            .iter()
            .map(|id| {
                members
                    .iter()
                    .find(|member| &member.id == id)
                    .map_or(id.as_str(), |member| member.name.as_str())
            })
            .collect();
        format!("{}: {}", issue_code_label(&issue.code), names.join(", "))
    })
    .collect();
    let (unbounded, warnings): (Vec<String>, Vec<String>) = warnings
        .into_iter()
        .partition(|warning| warning.starts_with("unbounded-loop:"));
    issues.extend(unbounded.into_iter().next());
    WorkflowPreview {
        ok: issues.is_empty(),
        issues,
        warnings,
        edges,
        agents,
        mermaid: js_trim(source).to_string(),
    }
}

pub fn apply_workflow_preview(
    doc: &TeamDocument,
    group: &TeamDocumentGroup,
    preview: &WorkflowPreview,
    at: &str,
) -> TeamDocument {
    let team_ids: HashSet<String> = members_of(doc, &group.id)
        .into_iter()
        .map(|member| member.id)
        .collect();
    let mut next = doc.clone();
    for agent in &mut next.agents {
        if let Some(patch) = preview.agents.iter().find(|patch| patch.id == agent.id) {
            agent.parent_id = patch.parent_id.clone();
            if let Some(instructions) = &patch.instructions {
                agent.instructions = instructions.clone();
            }
            agent.x = patch.x;
            agent.y = patch.y;
        }
    }
    next.edges
        .retain(|edge| !(team_ids.contains(&edge.source) && team_ids.contains(&edge.target)));
    next.edges.extend(preview.edges.iter().cloned());
    next.updated_at = at.to_string();
    next
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(super) mod tests {
    use super::super::workflow_proposal::task_plan_proposal;
    use super::*;
    use ortres_shared::team_planning::TaskPriority;

    pub(crate) const AT: &str = "2026-12-05T00:00:00.000Z";

    pub(crate) fn agent(id: &str, name: &str) -> Value {
        json!({
            "id": id, "name": name, "role": "Member", "providerInstanceId": "codex",
            "providerLabel": "Codex", "harness": "Codex", "model": "gpt-5", "skills": [],
            "status": "idle", "currentTask": "", "progress": 0, "parentId": null,
            "groupId": "team-1", "instructions": "", "maxDelegationDepth": 3,
            "executionMode": "manual", "x": 0, "y": 0,
        })
    }

    pub(crate) fn group() -> TeamDocumentGroup {
        serde_json::from_value(json!({
            "id": "team-1", "name": "Delivery", "description": "Builds the thing",
            "leaderId": "m", "deputyId": "m", "ownerIsUser": false,
        }))
        .expect("group")
    }

    pub(crate) fn base_doc() -> TeamDocument {
        let mut manager = agent("m", "Manager");
        manager["role"] = json!("Manager");
        manager["instructions"] = json!("Manage the team.");
        let mut worker = agent("w", "Worker");
        worker["parentId"] = json!("m");
        worker["instructions"] = json!("Build the backend.");
        let mut other = agent("o", "Other");
        other["parentId"] = json!("m");
        other["instructions"] = json!("Review the work.");
        serde_json::from_value(json!({
            "version": 1, "projectId": "project-1", "agents": [manager, worker, other],
            "edges": [
                { "id": "e1", "source": "m", "target": "w", "kind": "delegation", "condition": "always" },
                { "id": "e2", "source": "m", "target": "o", "kind": "delegation", "condition": "always" },
            ],
            "groups": [group()],
            "tasks": [{
                "id": "task-1", "agentId": "w", "title": "Existing", "status": "queued",
                "progress": 0, "startedAt": AT, "finishedAt": null, "result": "", "assignedBy": "m",
            }],
            "proposals": [], "updatedAt": AT,
        }))
        .expect("doc")
    }

    fn item(key: &str, title: &str, assignee: &str, depends_on: &[&str]) -> TaskPlanItem {
        TaskPlanItem {
            key: key.into(),
            title: title.into(),
            description: None,
            assignee_id: assignee.into(),
            priority: TaskPriority::Low,
            expected_output: None,
            depends_on: (!depends_on.is_empty())
                .then(|| depends_on.iter().map(|d| (*d).to_string()).collect()),
            parent_todo_id: None,
        }
    }

    fn planned(doc: &TeamDocument, caller: &str, plan: &[TaskPlanItem]) -> PlannedTasks {
        plan_tasks(&PlanTasksInput {
            doc,
            group: &group(),
            caller_member_id: caller,
            goal: "Ship it",
            plan,
            at: AT,
        })
    }

    #[test]
    fn gives_a_member_only_itself_its_tasks_and_contacts() {
        let brief = build_member_brief(&base_doc(), &group(), "w").expect("brief");
        assert_eq!(brief["member"]["id"], "w");
        assert_eq!(brief["member"]["instructions"], "Build the backend.");
        assert_eq!(brief["tasks"][0]["id"], "task-1");
        assert_eq!(brief["tasks"].as_array().expect("tasks").len(), 1);
        assert_eq!(brief["allowedContacts"], json!({ "w": ["m"] }));
        assert_eq!(brief["contacts"][0]["id"], "m");
        assert_eq!(brief["contacts"].as_array().expect("contacts").len(), 1);
    }

    #[test]
    fn creates_queued_tasks_with_dependencies_and_a_project_todo() {
        let mut api = item("api", "Build the API", "w", &[]);
        api.priority = TaskPriority::High;
        api.parent_todo_id = Some("task-1".into());
        let mut ui = item("ui", "Build the UI", "o", &["api"]);
        ui.priority = TaskPriority::Medium;
        let result = planned(&base_doc(), "m", &[api, ui]);
        assert!(result.ok);
        assert_eq!(result.tasks.len(), 2);
        let first = &result.tasks[0];
        assert_eq!(first.agent_id, "w");
        assert_eq!(first.status, "queued");
        assert_eq!(first.assigned_by.as_deref(), Some("m"));
        assert_eq!(first.parent_todo_id.as_deref(), Some("task-1"));
        assert_eq!(result.tasks[1].depends_on, Some(vec![first.id.clone()]));
        assert_eq!(
            add_tasks_to_document(&base_doc(), &result.tasks, AT)
                .tasks
                .len(),
            3
        );
    }

    #[test]
    fn rejects_an_unknown_member_a_cycle_and_an_unauthorized_assignee() {
        let has = |result: &PlannedTasks, code: TaskPlanIssueCode| {
            assert!(!result.ok);
            assert!(result.issues.iter().any(|issue| issue.code == code));
        };
        has(
            &planned(&base_doc(), "m", &[item("a", "A", "nobody", &[])]),
            TaskPlanIssueCode::UnknownMember,
        );
        has(
            &planned(
                &base_doc(),
                "m",
                &[item("a", "A", "w", &["b"]), item("b", "B", "w", &["a"])],
            ),
            TaskPlanIssueCode::Cycle,
        );
        has(
            &planned(&base_doc(), "w", &[item("a", "A", "o", &[])]),
            TaskPlanIssueCode::UnauthorizedAssignee,
        );
    }

    #[test]
    fn retrying_the_same_plan_creates_nothing_twice() {
        let plan = [item("a", "A", "w", &[])];
        let first = planned(&base_doc(), "m", &plan);
        let with_tasks = add_tasks_to_document(&base_doc(), &first.tasks, AT);
        let retry = planned(&with_tasks, "m", &plan);
        assert!(retry.tasks.is_empty());
        assert_eq!(retry.signature, first.signature);
        assert_eq!(
            add_tasks_to_document(&with_tasks, &retry.tasks, AT)
                .tasks
                .len(),
            2
        );
    }

    #[test]
    fn stores_a_plan_as_a_proposal_once() {
        let result = planned(&base_doc(), "m", &[item("a", "A", "w", &[])]);
        let mut approving = group();
        approving.require_approval = Some(true);
        let proposal: TeamProposal = task_plan_proposal(
            &approving,
            "m",
            "Ship it",
            &result.tasks,
            &result.signature,
            AT,
        )
        .into();
        let (first, existing) = upsert_proposal(&base_doc(), proposal.clone(), AT);
        assert!(!existing);
        let (again, existing) = upsert_proposal(&first, proposal, AT);
        assert!(existing);
        assert_eq!(again.proposals.expect("proposals").len(), 1);
    }

    #[test]
    fn validates_against_existing_members_and_reports_unknown_nodes() {
        let preview = preview_workflow(
            &base_doc(),
            &group(),
            "flowchart LR\n m[\"Manager\"] -->|delegates| w[\"Worker\"]\n m -->|delegates| ghost[\"Ghost\"]",
        );
        assert!(!preview.ok);
        assert!(
            preview
                .issues
                .iter()
                .any(|issue| issue.contains("Unknown members: Ghost"))
        );
    }

    #[test]
    fn applies_valid_links_and_retrying_replaces_them() {
        let preview = preview_workflow(
            &base_doc(),
            &group(),
            "flowchart LR\n m[\"Manager\"] -->|delegates| w[\"Worker\"]\n m -->|delegates| o[\"Other\"]",
        );
        assert!(preview.ok, "{:?}", preview.issues);
        let pairs = |doc: &TeamDocument| {
            doc.edges
                .iter()
                .map(|edge| format!("{}>{}", edge.source, edge.target))
                .collect::<Vec<_>>()
        };
        let applied = apply_workflow_preview(&base_doc(), &group(), &preview, AT);
        assert_eq!(pairs(&applied), ["m>w", "m>o"]);
        let retried = apply_workflow_preview(&applied, &group(), &preview, AT);
        assert_eq!(pairs(&retried), ["m>w", "m>o"]);
    }

    #[test]
    fn accepts_a_delegate_and_reports_to_pair_without_a_cap() {
        let preview = preview_workflow(
            &base_doc(),
            &group(),
            "flowchart LR\n m[\"Manager\"] -->|delegates| w[\"Worker\"]\n w -->|reports to| m",
        );
        assert!(preview.ok, "{:?}", preview.issues);
    }

    #[test]
    fn refuses_an_uncapped_loop_when_another_loop_is_capped() {
        let preview = preview_workflow(
            &base_doc(),
            &group(),
            "flowchart LR\n m[\"Manager\"] -->|delegates max 3| w[\"Worker\"]\n w -->|delegates| m\n m -->|delegates| o[\"Other\"]\n o -->|delegates| m",
        );
        assert!(!preview.ok);
        let issue = preview
            .issues
            .iter()
            .find(|issue| issue.starts_with("unbounded-loop:"))
            .expect("issue");
        assert!(issue.contains("Manager"));
        assert!(issue.contains("Other"));
    }

    #[test]
    fn refuses_an_uncapped_loop() {
        let preview = preview_workflow(
            &base_doc(),
            &group(),
            "flowchart LR\n m[\"Manager\"] -->|delegates| w[\"Worker\"]\n w -->|delegates| m",
        );
        assert!(!preview.ok);
        assert!(
            preview
                .issues
                .iter()
                .any(|issue| issue.starts_with("unbounded-loop:"))
        );
    }
}
