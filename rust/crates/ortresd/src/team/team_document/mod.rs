#![allow(dead_code)]

//! Port of `apps/server/src/team/teamDocument.ts` lines 1–303 (part 1 of 4).
//!
//! Shared types and the first part of the module: `TeamDocumentAgent`,
//! `TeamDocumentGroup`, `TeamDocumentEdge`, `TeamDocumentTask`,
//! `TeamTaskPlanProposal`, `TeamWorkflowProposal`, `TeamProposal`,
//! `TeamDocument`, `parseTeamDocument`, `membersOf`, `groupOf`, `managerIdOf`,
//! `resolveTeamExecutionMode`, `memberForThread`, `allowedContactsOf`,
//! `tasksOfTeam`, `buildBrief`. Depends on the `teamPlanning` (#1975),
//! `teamWorkflow` (#1976, #2121) and `teamWork` (#1309) ports; the remaining
//! declarations (lines 304–936) belong to parts 2–4.
//!
//! The brief/workflow helpers from those ports are reused directly.

pub mod board_and_rules;
pub mod build_member_brief;
pub mod issue_references;
pub mod live_work;
pub mod workflow_proposal;

use std::collections::HashMap;

use ortres_shared::team_planning::{
    TeamBrief, TeamBriefConstraints, TeamBriefEdge, TeamBriefInput, TeamBriefInputTeam,
    TeamBriefMember, TeamBriefTask, TeamBriefTodo, TeamEdgeKind, TeamMemberStatus,
    build_team_brief, member_allowed_contacts,
};
use ortres_shared::team_workflow::workflow_extract::{
    WorkflowIssueCode, WorkflowValidationAgent, WorkflowValidationEdge, validate_workflow,
};
use ortres_shared::team_workflow::{
    WorkflowAgentExport, WorkflowEdgeCondition, WorkflowEdgeExport, WorkflowEdgeKind,
    workflow_node_id_map, workflow_to_mermaid,
};

/// `TeamDocumentAgent`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TeamDocumentAgent {
    pub id: String,
    pub name: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub specialization: Option<String>,
    #[serde(rename = "providerInstanceId")]
    pub provider_instance_id: String,
    #[serde(
        rename = "providerLabel",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub provider_label: Option<String>,
    pub harness: String,
    pub model: String,
    pub skills: Vec<String>,
    #[serde(rename = "mcpTools", default, skip_serializing_if = "Option::is_none")]
    pub mcp_tools: Option<Vec<String>>,
    pub status: TeamMemberStatus,
    #[serde(rename = "currentTask")]
    pub current_task: String,
    pub progress: f64,
    #[serde(rename = "parentId")]
    pub parent_id: Option<String>,
    #[serde(rename = "groupId")]
    pub group_id: Option<String>,
    #[serde(rename = "threadId", default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    pub instructions: String,
    #[serde(rename = "maxDelegationDepth")]
    pub max_delegation_depth: u32,
    #[serde(rename = "executionMode")]
    pub execution_mode: String,
    #[serde(
        rename = "followsTeamAccess",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub follows_team_access: Option<bool>,
    #[serde(
        rename = "pausedByUser",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub paused_by_user: Option<serde_json::Value>,
    pub x: f64,
    pub y: f64,
}

/// `TeamDocumentGroup`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TeamDocumentGroup {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "leaderId", default, skip_serializing_if = "Option::is_none")]
    pub leader_id: Option<String>,
    #[serde(rename = "deputyId", default, skip_serializing_if = "Option::is_none")]
    pub deputy_id: Option<String>,
    #[serde(
        rename = "ownerIsUser",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub owner_is_user: Option<bool>,
    #[serde(
        rename = "requireApproval",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub require_approval: Option<bool>,
    #[serde(
        rename = "maxDelegationDepth",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub max_delegation_depth: Option<u32>,
    #[serde(
        rename = "defaultExecutionMode",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub default_execution_mode: Option<String>,
    #[serde(
        rename = "handoffLimit",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub handoff_limit: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<Vec<TeamDocumentRule>>,
    #[serde(rename = "ruleFiles", default, skip_serializing_if = "Option::is_none")]
    pub rule_files: Option<Vec<TeamDocumentRuleFile>>,
    #[serde(
        rename = "rulesFromChat",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub rules_from_chat: Option<serde_json::Value>,
    /// The highest card number the team has used.
    #[serde(rename = "cardCount", default, skip_serializing_if = "Option::is_none")]
    pub card_count: Option<u64>,
}

/// One of a team's rules.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TeamDocumentRule {
    pub text: String,
}

/// `TeamDocumentRuleFile`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TeamDocumentRuleFile {
    pub name: String,
    pub content: String,
}

/// `TeamDocumentEdge`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TeamDocumentEdge {
    pub id: String,
    pub source: String,
    pub target: String,
    pub kind: TeamEdgeKind,
    pub condition: WorkflowEdgeCondition,
    #[serde(rename = "maxLoops", default, skip_serializing_if = "Option::is_none")]
    pub max_loops: Option<u64>,
    /// When work goes along it, in the user's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

/// `TeamDocumentTask`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TeamDocumentTask {
    pub id: String,
    #[serde(rename = "agentId")]
    pub agent_id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub status: String,
    pub progress: f64,
    #[serde(rename = "startedAt")]
    pub started_at: String,
    #[serde(rename = "finishedAt")]
    pub finished_at: Option<String>,
    pub result: String,
    #[serde(
        rename = "assignedBy",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub assigned_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<u32>,
    #[serde(
        rename = "parentTaskId",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub parent_task_id: Option<String>,
    #[serde(rename = "dependsOn", default, skip_serializing_if = "Option::is_none")]
    pub depends_on: Option<Vec<String>>,
    #[serde(
        rename = "expectedOutput",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub expected_output: Option<String>,
    #[serde(
        rename = "parentTodoId",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub parent_todo_id: Option<String>,
    /// Its card number on the team's board (`#N`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub card: Option<u64>,
    /// The manager or the user took the card back to To do (`team_task_return`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub returned: Option<bool>,
    /// A turn that has a manager hand a stopped member's work on; it does not do that work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takeover: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue: Option<ortres_shared::team_planning::TeamBriefTaskQueue>,
}

/// `TeamTaskPlanProposal`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TeamTaskPlanProposal {
    pub id: String,
    pub kind: String,
    #[serde(rename = "createdBy")]
    pub created_by: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    pub signature: String,
    pub tasks: Vec<TeamDocumentTask>,
}

/// `TeamWorkflowProposalAgent`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TeamWorkflowProposalAgent {
    pub id: String,
    #[serde(rename = "parentId")]
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    pub x: f64,
    pub y: f64,
}

/// `TeamWorkflowProposal`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TeamWorkflowProposal {
    pub id: String,
    pub kind: String,
    #[serde(rename = "createdBy")]
    pub created_by: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    pub summary: String,
    pub mermaid: String,
    pub signature: String,
    pub edges: Vec<TeamDocumentEdge>,
    pub agents: Vec<TeamWorkflowProposalAgent>,
}

/// `TeamProposal`.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind")]
pub enum TeamProposal {
    #[serde(rename = "tasks")]
    Tasks {
        id: String,
        #[serde(rename = "createdBy")]
        created_by: String,
        #[serde(rename = "createdAt")]
        created_at: String,
        summary: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        goal: Option<String>,
        signature: String,
        tasks: Vec<TeamDocumentTask>,
    },
    #[serde(rename = "workflow")]
    Workflow {
        id: String,
        #[serde(rename = "createdBy")]
        created_by: String,
        #[serde(rename = "createdAt")]
        created_at: String,
        summary: String,
        mermaid: String,
        signature: String,
        edges: Vec<TeamDocumentEdge>,
        agents: Vec<TeamWorkflowProposalAgent>,
    },
}

/// `TeamDocument` (index signature fields kept as a flattened catch-all map).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TeamDocument {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    #[serde(rename = "projectId", default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub agents: Vec<TeamDocumentAgent>,
    pub edges: Vec<TeamDocumentEdge>,
    pub groups: Vec<TeamDocumentGroup>,
    pub tasks: Vec<TeamDocumentTask>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposals: Option<Vec<TeamProposal>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub messages: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<Vec<serde_json::Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub viewport: Option<serde_json::Value>,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
    #[serde(flatten)]
    pub extra: HashMap<String, serde_json::Value>,
}

pub fn parse_team_document(raw: Option<&str>) -> Option<TeamDocument> {
    let raw = raw?;
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let object = value.as_object()?;
    for key in ["agents", "edges", "groups", "tasks"] {
        if !object.get(key).is_some_and(serde_json::Value::is_array) {
            return None;
        }
    }
    serde_json::from_value(value).ok()
}

fn members_of(doc: &TeamDocument, group_id: &str) -> Vec<TeamDocumentAgent> {
    doc.agents
        .iter()
        .filter(|agent| agent.group_id.as_deref() == Some(group_id))
        .cloned()
        .collect()
}

fn group_of(doc: &TeamDocument, group_id: &str) -> Option<TeamDocumentGroup> {
    doc.groups
        .iter()
        .find(|group| group.id == group_id)
        .cloned()
}

pub fn manager_id_of(group: &TeamDocumentGroup) -> Option<String> {
    group.deputy_id.clone().or_else(|| group.leader_id.clone())
}

/// The access level a member actually runs with: its own explicit choice wins, a member following
/// the team takes the team's default. Mirrors the web's `resolveExecutionMode`, so a session the
/// manager starts over MCP and one the team chat starts resolve the same way.
pub fn resolve_team_execution_mode(
    agent: &TeamDocumentAgent,
    group: Option<&TeamDocumentGroup>,
) -> String {
    if agent.follows_team_access == Some(true)
        && let Some(default_mode) = group.and_then(|g| g.default_execution_mode.as_deref())
    {
        return default_mode.to_string();
    }
    agent.execution_mode.clone()
}

/// The workspace agent whose harness session is this thread, if it belongs to a team.
pub fn member_for_thread<'a>(
    doc: &'a TeamDocument,
    thread_id: &str,
) -> Option<(&'a TeamDocumentAgent, &'a TeamDocumentGroup)> {
    let agent = doc
        .agents
        .iter()
        .find(|candidate| candidate.thread_id.as_deref() == Some(thread_id))?;
    let group_id = agent.group_id.as_deref()?;
    let group = doc.groups.iter().find(|group| group.id == group_id)?;
    Some((agent, group))
}

fn allowed_contacts_of(
    doc: &TeamDocument,
    group: &TeamDocumentGroup,
    member_id: &str,
) -> Vec<String> {
    let Some(manager_id) = manager_id_of(group) else {
        return Vec::new();
    };
    let members = members_of(doc, &group.id);
    let brief_members: Vec<TeamBriefMember> = members.iter().map(brief_member).collect();
    let brief_edges: Vec<TeamBriefEdge> = doc.edges.iter().map(brief_edge).collect();
    member_allowed_contacts(ortres_shared::team_planning::MemberAllowedContactsInput {
        member_id,
        manager_id: &manager_id,
        members: &brief_members,
        edges: &brief_edges,
    })
}

fn tasks_of_team(doc: &TeamDocument, group_id: &str) -> Vec<TeamBriefTask> {
    let members = members_of(doc, group_id);
    let member_ids: std::collections::HashSet<&str> =
        members.iter().map(|m| m.id.as_str()).collect();
    doc.tasks
        .iter()
        .filter(|task| member_ids.contains(task.agent_id.as_str()))
        .map(|task| TeamBriefTask {
            id: task.id.clone(),
            title: task.title.clone(),
            status: task.status.clone(),
            assignee_id: task.agent_id.clone(),
            card: task.card,
            parent_todo_id: task.parent_todo_id.clone(),
            queue: task.queue.clone(),
        })
        .collect()
}

pub fn build_brief(
    doc: &TeamDocument,
    group: &TeamDocumentGroup,
    todos: &[TeamBriefTodo],
) -> TeamBrief {
    let members = members_of(doc, &group.id);
    let manager_id = manager_id_of(group)
        .unwrap_or_else(|| members.first().map(|m| m.id.clone()).unwrap_or_default());
    let manager = members.iter().find(|member| member.id == manager_id);
    let member_ids: std::collections::HashSet<&str> =
        members.iter().map(|m| m.id.as_str()).collect();
    let edges: Vec<&TeamDocumentEdge> = doc
        .edges
        .iter()
        .filter(|edge| {
            member_ids.contains(edge.source.as_str()) && member_ids.contains(edge.target.as_str())
        })
        .collect();
    let workflow_agents: Vec<WorkflowAgentExport> = members
        .iter()
        .map(|member| WorkflowAgentExport {
            id: member.id.clone(),
            name: member.name.clone(),
            instructions: Some(member.instructions.clone()),
        })
        .collect();
    let workflow_edges: Vec<WorkflowEdgeExport> = edges
        .iter()
        .map(|edge| WorkflowEdgeExport {
            source: edge.source.clone(),
            target: edge.target.clone(),
            kind: edge_kind(&edge.kind),
            condition: edge.condition,
            max_loops: edge.max_loops.map(|n| n as i64),
            label: edge.label.clone(),
        })
        .collect();
    let validation_issues: Vec<String> = validate_workflow(
        &members
            .iter()
            .map(|member| WorkflowValidationAgent {
                id: member.id.clone(),
                parent_id: member.parent_id.clone(),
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
                max_loops: edge.max_loops.map(|n| n as i64),
            })
            .collect::<Vec<_>>(),
        Some(&manager_id),
        None,
    )
    .iter()
    .map(|issue| {
        let names: Vec<String> = issue
            .agent_ids
            .iter()
            .map(|id| {
                members
                    .iter()
                    .find(|member| &member.id == id)
                    .map(|member| member.name.clone())
                    .unwrap_or_else(|| id.clone())
            })
            .collect();
        format!("{}: {}", issue_code_label(&issue.code), names.join(", "))
    })
    .collect();

    build_team_brief(TeamBriefInput {
        team: TeamBriefInputTeam {
            id: group.id.clone(),
            name: group.name.clone(),
            description: group.description.clone(),
            owner_is_user: group.owner_is_user == Some(true),
            manager_id: manager_id.clone(),
        },
        members: members.iter().map(brief_member).collect(),
        edges: edges.iter().map(|edge| brief_edge(edge)).collect(),
        tasks: tasks_of_team(doc, &group.id),
        todos: todos.to_vec(),
        workflow_mermaid: workflow_to_mermaid(&workflow_agents, &workflow_edges),
        workflow_node_ids: workflow_node_id_map(&workflow_agents).into_iter().collect(),
        validation_issues,
        constraints: TeamBriefConstraints {
            max_delegation_depth: group
                .max_delegation_depth
                .or_else(|| manager.map(|m| m.max_delegation_depth))
                .unwrap_or(3),
            execution_mode: manager
                .map(|m| m.execution_mode.clone())
                .unwrap_or_else(|| "manual".to_string()),
            approval_required: group.require_approval == Some(true),
        },
    })
}

fn edge_kind(kind: &TeamEdgeKind) -> WorkflowEdgeKind {
    match kind {
        TeamEdgeKind::Delegation => WorkflowEdgeKind::Delegation,
        TeamEdgeKind::Dependency => WorkflowEdgeKind::Dependency,
        TeamEdgeKind::Communication => WorkflowEdgeKind::Communication,
        TeamEdgeKind::Result => WorkflowEdgeKind::Result,
    }
}

fn issue_code_label(code: &WorkflowIssueCode) -> &'static str {
    match code {
        WorkflowIssueCode::UnboundedLoop => "unbounded-loop",
        WorkflowIssueCode::TooDeep => "too-deep",
        WorkflowIssueCode::TooManyReports => "too-many-reports",
        WorkflowIssueCode::Unreachable => "unreachable",
        WorkflowIssueCode::Isolated => "isolated",
        WorkflowIssueCode::MissingHarness => "missing-harness",
    }
}

fn brief_member(member: &TeamDocumentAgent) -> TeamBriefMember {
    TeamBriefMember {
        id: member.id.clone(),
        name: member.name.clone(),
        role: member.role.clone(),
        specialization: member.specialization.clone(),
        provider_label: member.provider_label.clone(),
        harness: (!member.harness.is_empty()).then(|| member.harness.clone()),
        model: (!member.model.is_empty()).then(|| member.model.clone()),
        skills: member.skills.clone(),
        status: member.status.clone(),
        current_task: (!member.current_task.is_empty()).then(|| member.current_task.clone()),
        progress: (member.progress != 0.0).then_some(member.progress),
        instructions: (!member.instructions.is_empty()).then(|| member.instructions.clone()),
    }
}

fn brief_edge(edge: &TeamDocumentEdge) -> TeamBriefEdge {
    TeamBriefEdge {
        id: edge.id.clone(),
        source: edge.source.clone(),
        target: edge.target.clone(),
        kind: edge.kind.clone(),
        condition: Some(edge.condition.as_str().to_string()),
        max_loops: edge.max_loops,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use ortres_shared::team_planning::TeamMemberStatus;

    const AT: &str = "2026-12-05T00:00:00.000Z";

    fn agent(id: &str, name: &str) -> TeamDocumentAgent {
        TeamDocumentAgent {
            id: id.to_string(),
            name: name.to_string(),
            role: "Member".to_string(),
            specialization: None,
            provider_instance_id: "codex".to_string(),
            provider_label: Some("Codex".to_string()),
            harness: "Codex".to_string(),
            model: "gpt-5".to_string(),
            skills: Vec::new(),
            mcp_tools: None,
            status: TeamMemberStatus::Idle,
            current_task: String::new(),
            progress: 0.0,
            parent_id: None,
            group_id: Some("team-1".to_string()),
            thread_id: None,
            instructions: String::new(),
            max_delegation_depth: 3,
            execution_mode: "manual".to_string(),
            follows_team_access: None,
            paused_by_user: None,
            x: 0.0,
            y: 0.0,
        }
    }

    fn group() -> TeamDocumentGroup {
        TeamDocumentGroup {
            id: "team-1".to_string(),
            name: "Delivery".to_string(),
            description: Some("Builds the thing".to_string()),
            leader_id: Some("m".to_string()),
            deputy_id: Some("m".to_string()),
            owner_is_user: Some(false),
            require_approval: None,
            max_delegation_depth: None,
            default_execution_mode: None,
            handoff_limit: None,
            rules: None,
            rule_files: None,
            rules_from_chat: None,
            card_count: None,
        }
    }

    fn base_doc() -> TeamDocument {
        let mut manager = agent("m", "Manager");
        manager.role = "Manager".to_string();
        manager.instructions = "Manage the team.".to_string();
        let mut worker = agent("w", "Worker");
        worker.parent_id = Some("m".to_string());
        worker.instructions = "Build the backend.".to_string();
        let mut other = agent("o", "Other");
        other.parent_id = Some("m".to_string());
        other.instructions = "Review the work.".to_string();
        TeamDocument {
            version: Some(1),
            project_id: Some("project-1".to_string()),
            agents: vec![manager, worker, other],
            edges: vec![
                TeamDocumentEdge {
                    id: "e1".to_string(),
                    source: "m".to_string(),
                    target: "w".to_string(),
                    kind: TeamEdgeKind::Delegation,
                    condition: WorkflowEdgeCondition::Always,
                    max_loops: None,
                    label: None,
                },
                TeamDocumentEdge {
                    id: "e2".to_string(),
                    source: "m".to_string(),
                    target: "o".to_string(),
                    kind: TeamEdgeKind::Delegation,
                    condition: WorkflowEdgeCondition::Always,
                    max_loops: None,
                    label: None,
                },
            ],
            groups: vec![group()],
            tasks: vec![TeamDocumentTask {
                id: "task-1".to_string(),
                agent_id: "w".to_string(),
                title: "Existing".to_string(),
                description: None,
                status: "queued".to_string(),
                progress: 0.0,
                started_at: AT.to_string(),
                finished_at: None,
                result: String::new(),
                assigned_by: Some("m".to_string()),
                depth: None,
                parent_task_id: None,
                depends_on: None,
                expected_output: None,
                parent_todo_id: None,
                card: None,
                returned: None,
                takeover: None,
                queue: None,
            }],
            proposals: Some(Vec::new()),
            messages: None,
            events: None,
            viewport: None,
            updated_at: AT.to_string(),
            extra: HashMap::new(),
        }
    }

    // TS: "includes only the team's members, their links and their tasks"
    #[test]
    fn brief_includes_only_team_members_links_and_tasks() {
        let mut doc = base_doc();
        let mut elsewhere = agent("x", "Elsewhere");
        elsewhere.group_id = Some("team-2".to_string());
        doc.agents.push(elsewhere);
        doc.edges.push(TeamDocumentEdge {
            id: "e3".to_string(),
            source: "m".to_string(),
            target: "x".to_string(),
            kind: TeamEdgeKind::Delegation,
            condition: WorkflowEdgeCondition::Always,
            max_loops: None,
            label: None,
        });
        doc.tasks.push(TeamDocumentTask {
            id: "task-2".to_string(),
            agent_id: "x".to_string(),
            title: "Other team".to_string(),
            description: None,
            status: "queued".to_string(),
            progress: 0.0,
            started_at: AT.to_string(),
            finished_at: None,
            result: String::new(),
            assigned_by: None,
            depth: None,
            parent_task_id: None,
            depends_on: None,
            expected_output: None,
            parent_todo_id: None,
            card: None,
            returned: None,
            takeover: None,
            queue: None,
        });
        let brief = build_brief(&doc, &group(), &[]);
        let member_ids: Vec<&str> = brief.members.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(member_ids, ["m", "w", "o"]);
        let edge_ids: Vec<&str> = brief.edges.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(edge_ids, ["e1", "e2"]);
        let task_ids: Vec<&str> = brief.tasks.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(task_ids, ["task-1"]);
        assert_eq!(brief.allowed_contacts["m"], ["w", "o"]);
        assert_eq!(brief.allowed_contacts["w"], ["m"]);
        assert!(
            brief.workflow_mermaid.contains("Manager"),
            "{}",
            brief.workflow_mermaid
        );
        assert_eq!(
            brief
                .members
                .iter()
                .find(|m| m.id == "m")
                .and_then(|m| m.instructions.as_deref()),
            Some("Manage the team.")
        );
        assert_eq!(
            brief
                .members
                .iter()
                .find(|m| m.id == "w")
                .and_then(|m| m.instructions.as_deref()),
            Some("Build the backend.")
        );
        assert_eq!(brief.workflow_node_ids["m"], "manager");
        assert_eq!(brief.workflow_node_ids["w"], "worker");
        assert_eq!(brief.workflow_node_ids["o"], "other");
    }

    // TS: "resolves a following member to the team default and keeps explicit choices"
    #[test]
    fn resolves_following_member_to_team_default() {
        let mut supervised = agent("a", "A");
        supervised.execution_mode = "supervised".to_string();
        supervised.follows_team_access = Some(true);
        let mut group = group();
        group.default_execution_mode = Some("autonomous".to_string());
        assert_eq!(
            resolve_team_execution_mode(&supervised, Some(&group)),
            "autonomous"
        );

        let mut manual = agent("b", "B");
        manual.follows_team_access = Some(false);
        assert_eq!(resolve_team_execution_mode(&manual, Some(&group)), "manual");
        manual.follows_team_access = Some(true);
        assert_eq!(resolve_team_execution_mode(&manual, None), "manual");
    }

    #[test]
    fn parse_team_document_requires_core_arrays() {
        assert_eq!(parse_team_document(None), None);
        assert_eq!(parse_team_document(Some("not json")), None);
        assert_eq!(parse_team_document(Some("{}")), None);
        let raw = serde_json::to_string(&base_doc()).expect("json");
        let parsed = parse_team_document(Some(&raw)).expect("parsed");
        assert_eq!(parsed.agents.len(), 3);
        assert_eq!(parsed.edges.len(), 2);
    }

    #[test]
    fn manager_prefers_deputy_then_leader() {
        let mut group = group();
        group.deputy_id = None;
        assert_eq!(manager_id_of(&group).as_deref(), Some("m"));
        group.leader_id = None;
        assert_eq!(manager_id_of(&group), None);
        group.deputy_id = Some("d".to_string());
        assert_eq!(manager_id_of(&group).as_deref(), Some("d"));
    }
}
