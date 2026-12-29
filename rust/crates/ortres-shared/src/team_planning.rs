#![allow(dead_code, clippy::collapsible_if)]

//! Ported from `packages/shared/src/teamPlanning.ts`.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TeamMemberStatus {
    #[serde(rename = "idle")]
    Idle,
    #[serde(rename = "planning")]
    Planning,
    #[serde(rename = "running")]
    Running,
    #[serde(rename = "waiting")]
    Waiting,
    #[serde(rename = "blocked")]
    Blocked,
    #[serde(rename = "completed")]
    Completed,
    #[serde(rename = "failed")]
    Failed,
    #[serde(rename = "paused")]
    Paused,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeamBriefMember {
    pub id: String,
    pub name: String,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub specialization: Option<String>,
    #[serde(rename = "providerLabel")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub skills: Vec<String>,
    pub status: TeamMemberStatus,
    #[serde(rename = "currentTask")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_task: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TeamEdgeKind {
    #[serde(rename = "delegation")]
    Delegation,
    #[serde(rename = "dependency")]
    Dependency,
    #[serde(rename = "communication")]
    Communication,
    #[serde(rename = "result")]
    Result,
}

impl TeamEdgeKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Delegation => "delegation",
            Self::Dependency => "dependency",
            Self::Communication => "communication",
            Self::Result => "result",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeamBriefEdge {
    pub id: String,
    pub source: String,
    pub target: String,
    pub kind: TeamEdgeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    #[serde(rename = "maxLoops")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_loops: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamBriefTaskQueue {
    #[serde(rename = "groupId")]
    pub group_id: String,
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pool: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub urgent: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeamBriefTask {
    pub id: String,
    pub title: String,
    pub status: String,
    #[serde(rename = "assigneeId")]
    pub assignee_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card: Option<u64>,
    #[serde(rename = "parentTodoId")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_todo_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub queue: Option<TeamBriefTaskQueue>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeamBriefTodo {
    pub id: String,
    pub title: String,
    pub status: String,
    #[serde(rename = "parentTodoId")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_todo_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeamBriefConstraints {
    #[serde(rename = "maxDelegationDepth")]
    pub max_delegation_depth: u32,
    #[serde(rename = "executionMode")]
    pub execution_mode: String,
    #[serde(rename = "approvalRequired")]
    pub approval_required: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeamBriefInputTeam {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "ownerIsUser")]
    pub owner_is_user: bool,
    #[serde(rename = "managerId")]
    pub manager_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeamBriefInput {
    pub team: TeamBriefInputTeam,
    pub members: Vec<TeamBriefMember>,
    pub edges: Vec<TeamBriefEdge>,
    pub tasks: Vec<TeamBriefTask>,
    pub todos: Vec<TeamBriefTodo>,
    #[serde(rename = "workflowMermaid")]
    pub workflow_mermaid: String,
    #[serde(rename = "workflowNodeIds")]
    pub workflow_node_ids: HashMap<String, String>,
    #[serde(rename = "validationIssues")]
    pub validation_issues: Vec<String>,
    pub constraints: TeamBriefConstraints,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TeamBrief {
    pub team: TeamBriefInputTeam,
    pub members: Vec<TeamBriefMember>,
    pub edges: Vec<TeamBriefEdge>,
    pub tasks: Vec<TeamBriefTask>,
    pub todos: Vec<TeamBriefTodo>,
    #[serde(rename = "workflowMermaid")]
    pub workflow_mermaid: String,
    #[serde(rename = "workflowNodeIds")]
    pub workflow_node_ids: HashMap<String, String>,
    #[serde(rename = "validationIssues")]
    pub validation_issues: Vec<String>,
    pub constraints: TeamBriefConstraints,
    #[serde(rename = "allowedContacts")]
    pub allowed_contacts: HashMap<String, Vec<String>>,
}

pub fn members_linked_in_workflow(a: &str, b: &str, edges: &[TeamBriefEdge]) -> bool {
    a != b
        && edges.iter().any(|edge| {
            (edge.source == a && edge.target == b) || (edge.source == b && edge.target == a)
        })
}

pub struct MemberAllowedContactsInput<'a> {
    pub member_id: &'a str,
    pub manager_id: &'a str,
    pub members: &'a [TeamBriefMember],
    pub edges: &'a [TeamBriefEdge],
}

pub fn member_allowed_contacts(input: MemberAllowedContactsInput) -> Vec<String> {
    let member_ids: HashSet<&str> = input.members.iter().map(|m| m.id.as_str()).collect();
    if input.member_id == input.manager_id {
        return input
            .members
            .iter()
            .map(|m| m.id.clone())
            .filter(|id| id != input.member_id)
            .collect();
    }
    input
        .members
        .iter()
        .map(|m| m.id.clone())
        .filter(|id| {
            id != input.member_id
                && member_ids.contains(id.as_str())
                && members_linked_in_workflow(input.member_id, id, input.edges)
        })
        .collect()
}

pub fn build_team_brief(input: TeamBriefInput) -> TeamBrief {
    let mut allowed_contacts: HashMap<String, Vec<String>> = HashMap::new();
    for member in &input.members {
        allowed_contacts.insert(
            member.id.clone(),
            member_allowed_contacts(MemberAllowedContactsInput {
                member_id: &member.id,
                manager_id: &input.team.manager_id,
                members: &input.members,
                edges: &input.edges,
            }),
        );
    }
    TeamBrief {
        team: input.team,
        members: input.members,
        edges: input.edges,
        tasks: input.tasks,
        todos: input.todos,
        workflow_mermaid: input.workflow_mermaid,
        workflow_node_ids: input.workflow_node_ids,
        validation_issues: input.validation_issues,
        constraints: input.constraints,
        allowed_contacts,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskPriority {
    Low,
    Medium,
    High,
    Critical,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskPlanItem {
    pub key: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "assigneeId")]
    pub assignee_id: String,
    pub priority: TaskPriority,
    #[serde(rename = "expectedOutput")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_output: Option<String>,
    #[serde(rename = "dependsOn")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub depends_on: Option<Vec<String>>,
    #[serde(rename = "parentTodoId")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_todo_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TaskPlanIssueCode {
    #[serde(rename = "empty-plan")]
    EmptyPlan,
    #[serde(rename = "missing-title")]
    MissingTitle,
    #[serde(rename = "missing-assignee")]
    MissingAssignee,
    #[serde(rename = "unknown-member")]
    UnknownMember,
    #[serde(rename = "unauthorized-assignee")]
    UnauthorizedAssignee,
    #[serde(rename = "duplicate-key")]
    DuplicateKey,
    #[serde(rename = "unknown-dependency")]
    UnknownDependency,
    #[serde(rename = "self-dependency")]
    SelfDependency,
    #[serde(rename = "cycle")]
    Cycle,
    #[serde(rename = "depth-exceeded")]
    DepthExceeded,
    #[serde(rename = "invalid-priority")]
    InvalidPriority,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskPlanIssue {
    pub code: TaskPlanIssueCode,
    pub message: String,
    #[serde(rename = "taskKey")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_key: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ValidateTaskPlanInput {
    pub plan: Vec<TaskPlanItem>,
    pub members: Vec<TeamBriefMember>,
    pub edges: Vec<TeamBriefEdge>,
    pub manager_id: String,
    pub caller_member_id: Option<String>,
    pub max_delegation_depth: u32,
}

pub const PRIORITIES: &[TaskPriority] = &[
    TaskPriority::Low,
    TaskPriority::Medium,
    TaskPriority::High,
    TaskPriority::Critical,
];

pub fn find_cycle(keys: &HashSet<String>, deps: &HashMap<String, Vec<String>>) -> bool {
    let mut visiting: HashSet<String> = HashSet::new();
    let mut done: HashSet<String> = HashSet::new();

    fn walk(
        key: &str,
        keys: &HashSet<String>,
        deps: &HashMap<String, Vec<String>>,
        visiting: &mut HashSet<String>,
        done: &mut HashSet<String>,
    ) -> bool {
        if done.contains(key) {
            return false;
        }
        if visiting.contains(key) {
            return true;
        }
        visiting.insert(key.to_string());
        if let Some(dependencies) = deps.get(key) {
            for dep in dependencies {
                if keys.contains(dep) && walk(dep, keys, deps, visiting, done) {
                    return true;
                }
            }
        }
        visiting.remove(key);
        done.insert(key.to_string());
        false
    }

    for key in keys {
        if walk(key, keys, deps, &mut visiting, &mut done) {
            return true;
        }
    }
    false
}

pub fn dependency_depth(
    key: &str,
    deps: &HashMap<String, Vec<String>>,
    keys: &HashSet<String>,
    memo: &mut HashMap<String, usize>,
) -> usize {
    if let Some(&cached) = memo.get(key) {
        return cached;
    }
    let mut depth = 1;
    if let Some(dependencies) = deps.get(key) {
        for dep in dependencies {
            if !keys.contains(dep) {
                continue;
            }
            let d = dependency_depth(dep, deps, keys, memo);
            depth = depth.max(1 + d);
        }
    }
    memo.insert(key.to_string(), depth);
    depth
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValidateTaskPlanOutput {
    pub ok: bool,
    pub issues: Vec<TaskPlanIssue>,
}

pub fn validate_task_plan(input: ValidateTaskPlanInput) -> ValidateTaskPlanOutput {
    let mut issues: Vec<TaskPlanIssue> = Vec::new();
    if input.plan.is_empty() {
        issues.push(TaskPlanIssue {
            code: TaskPlanIssueCode::EmptyPlan,
            message: "A task plan needs at least one task.".to_string(),
            task_key: None,
        });
        return ValidateTaskPlanOutput { ok: false, issues };
    }

    let member_ids: HashSet<String> = input.members.iter().map(|m| m.id.clone()).collect();
    let caller_contacts: Option<HashSet<String>> = match &input.caller_member_id {
        None => None,
        Some(caller_id) if caller_id == &input.manager_id => None,
        Some(caller_id) => Some(
            member_allowed_contacts(MemberAllowedContactsInput {
                member_id: caller_id,
                manager_id: &input.manager_id,
                members: &input.members,
                edges: &input.edges,
            })
            .into_iter()
            .collect(),
        ),
    };

    let mut keys: HashSet<String> = HashSet::new();
    let mut duplicate_keys: HashSet<String> = HashSet::new();
    let mut deps: HashMap<String, Vec<String>> = HashMap::new();

    for task in &input.plan {
        let key = task.key.trim().to_string();
        if key.is_empty() {
            issues.push(TaskPlanIssue {
                code: TaskPlanIssueCode::MissingTitle,
                message: "Every task needs a key.".to_string(),
                task_key: None,
            });
            continue;
        }
        if keys.contains(&key) {
            duplicate_keys.insert(key.clone());
            issues.push(TaskPlanIssue {
                code: TaskPlanIssueCode::DuplicateKey,
                message: format!("Task key \"{}\" is used more than once.", key),
                task_key: Some(key.clone()),
            });
        }
        keys.insert(key.clone());
        deps.insert(key.clone(), task.depends_on.clone().unwrap_or_default());

        if task.title.trim().is_empty() {
            issues.push(TaskPlanIssue {
                code: TaskPlanIssueCode::MissingTitle,
                message: format!("Task \"{}\" needs a title.", key),
                task_key: Some(key.clone()),
            });
        }
        if task.assignee_id.trim().is_empty() {
            issues.push(TaskPlanIssue {
                code: TaskPlanIssueCode::MissingAssignee,
                message: format!("Task \"{}\" needs an assignee.", key),
                task_key: Some(key.clone()),
            });
        } else if !member_ids.contains(&task.assignee_id) {
            issues.push(TaskPlanIssue {
                code: TaskPlanIssueCode::UnknownMember,
                message: format!(
                    "Task \"{}\" is assigned to a member who is not on this team.",
                    key
                ),
                task_key: Some(key.clone()),
            });
        } else if let Some(contacts) = &caller_contacts {
            if !contacts.contains(&task.assignee_id) {
                issues.push(TaskPlanIssue {
                    code: TaskPlanIssueCode::UnauthorizedAssignee,
                    message: format!(
                        "Task \"{}\" is assigned to a member this caller may not work with.",
                        key
                    ),
                    task_key: Some(key.clone()),
                });
            }
        }

        let priority_valid = matches!(
            task.priority,
            TaskPriority::Low | TaskPriority::Medium | TaskPriority::High | TaskPriority::Critical
        );
        if !priority_valid {
            issues.push(TaskPlanIssue {
                code: TaskPlanIssueCode::InvalidPriority,
                message: format!("Task \"{}\" has an unknown priority.", key),
                task_key: Some(key.clone()),
            });
        }

        if let Some(depends_on) = &task.depends_on {
            for dep in depends_on {
                if dep == &key {
                    issues.push(TaskPlanIssue {
                        code: TaskPlanIssueCode::SelfDependency,
                        message: format!("Task \"{}\" cannot depend on itself.", key),
                        task_key: Some(key.clone()),
                    });
                }
            }
        }
    }

    for task in &input.plan {
        let key = task.key.trim().to_string();
        if let Some(depends_on) = &task.depends_on {
            for dep in depends_on {
                if dep != &key && !keys.contains(dep) {
                    issues.push(TaskPlanIssue {
                        code: TaskPlanIssueCode::UnknownDependency,
                        message: format!(
                            "Task \"{}\" depends on an unknown task \"{}\".",
                            key, dep
                        ),
                        task_key: Some(key.clone()),
                    });
                }
            }
        }
    }

    let valid_keys: HashSet<String> = keys
        .iter()
        .filter(|k| !duplicate_keys.contains(*k))
        .cloned()
        .collect();

    if find_cycle(&valid_keys, &deps) {
        issues.push(TaskPlanIssue {
            code: TaskPlanIssueCode::Cycle,
            message: "Task dependencies contain a cycle.".to_string(),
            task_key: None,
        });
    } else {
        let mut memo: HashMap<String, usize> = HashMap::new();
        for key in &valid_keys {
            let depth = dependency_depth(key, &deps, &valid_keys, &mut memo);
            if depth as u32 > input.max_delegation_depth {
                issues.push(TaskPlanIssue {
                    code: TaskPlanIssueCode::DepthExceeded,
                    message: format!(
                        "Task \"{}\" is deeper than the team's delegation limit ({}).",
                        key, input.max_delegation_depth
                    ),
                    task_key: Some(key.clone()),
                });
            }
        }
    }

    let ok = issues.is_empty();
    ValidateTaskPlanOutput { ok, issues }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn test_members() -> Vec<TeamBriefMember> {
        vec![
            TeamBriefMember {
                id: "mgr".to_string(),
                name: "Deputy".to_string(),
                role: "Project Manager".to_string(),
                specialization: None,
                provider_label: None,
                harness: None,
                model: None,
                skills: vec!["planning".to_string()],
                status: TeamMemberStatus::Idle,
                current_task: None,
                progress: None,
                instructions: Some("Plan the team's work and hand tasks out.".to_string()),
            },
            TeamBriefMember {
                id: "a".to_string(),
                name: "Backend".to_string(),
                role: "Engineer".to_string(),
                specialization: None,
                provider_label: None,
                harness: None,
                model: None,
                skills: vec!["oauth".to_string()],
                status: TeamMemberStatus::Running,
                current_task: None,
                progress: None,
                instructions: None,
            },
            TeamBriefMember {
                id: "b".to_string(),
                name: "Frontend".to_string(),
                role: "Engineer".to_string(),
                specialization: None,
                provider_label: None,
                harness: None,
                model: None,
                skills: vec!["react".to_string()],
                status: TeamMemberStatus::Idle,
                current_task: None,
                progress: None,
                instructions: None,
            },
            TeamBriefMember {
                id: "c".to_string(),
                name: "QA".to_string(),
                role: "Reviewer".to_string(),
                specialization: None,
                provider_label: None,
                harness: None,
                model: None,
                skills: vec!["testing".to_string()],
                status: TeamMemberStatus::Waiting,
                current_task: None,
                progress: None,
                instructions: None,
            },
        ]
    }

    fn test_edges() -> Vec<TeamBriefEdge> {
        vec![
            TeamBriefEdge {
                id: "e1".to_string(),
                source: "mgr".to_string(),
                target: "a".to_string(),
                kind: TeamEdgeKind::Delegation,
                condition: None,
                max_loops: None,
            },
            TeamBriefEdge {
                id: "e2".to_string(),
                source: "mgr".to_string(),
                target: "b".to_string(),
                kind: TeamEdgeKind::Delegation,
                condition: None,
                max_loops: None,
            },
            TeamBriefEdge {
                id: "e3".to_string(),
                source: "a".to_string(),
                target: "c".to_string(),
                kind: TeamEdgeKind::Communication,
                condition: None,
                max_loops: None,
            },
            TeamBriefEdge {
                id: "e4".to_string(),
                source: "b".to_string(),
                target: "a".to_string(),
                kind: TeamEdgeKind::Dependency,
                condition: None,
                max_loops: None,
            },
            TeamBriefEdge {
                id: "e5".to_string(),
                source: "a".to_string(),
                target: "gone".to_string(),
                kind: TeamEdgeKind::Delegation,
                condition: None,
                max_loops: None,
            },
        ]
    }

    fn base_plan(overrides: TaskPlanItem) -> TaskPlanItem {
        overrides
    }

    fn default_plan_item(key: &str, title: &str, assignee: &str) -> TaskPlanItem {
        TaskPlanItem {
            key: key.to_string(),
            title: title.to_string(),
            description: None,
            assignee_id: assignee.to_string(),
            priority: TaskPriority::Medium,
            expected_output: None,
            depends_on: None,
            parent_todo_id: None,
        }
    }

    fn validate(plan: Vec<TaskPlanItem>, caller_member_id: Option<&str>) -> ValidateTaskPlanOutput {
        validate_task_plan(ValidateTaskPlanInput {
            plan,
            members: test_members(),
            edges: test_edges(),
            manager_id: "mgr".to_string(),
            caller_member_id: caller_member_id.map(|s| s.to_string()),
            max_delegation_depth: 3,
        })
    }

    #[test]
    fn derives_manager_and_member_allowed_contacts() {
        let members = test_members();
        let edges = test_edges();
        assert_eq!(
            member_allowed_contacts(MemberAllowedContactsInput {
                member_id: "mgr",
                manager_id: "mgr",
                members: &members,
                edges: &edges
            }),
            vec!["a", "b", "c"]
        );
        assert_eq!(
            member_allowed_contacts(MemberAllowedContactsInput {
                member_id: "a",
                manager_id: "mgr",
                members: &members,
                edges: &edges
            }),
            vec!["mgr", "b", "c"]
        );
        assert_eq!(
            member_allowed_contacts(MemberAllowedContactsInput {
                member_id: "b",
                manager_id: "mgr",
                members: &members,
                edges: &edges
            }),
            vec!["mgr", "a"]
        );
    }

    #[test]
    fn returns_canonical_brief_for_one_team_only() {
        let members = test_members();
        let edges = test_edges();
        let brief = build_team_brief(TeamBriefInput {
            team: TeamBriefInputTeam {
                id: "team".to_string(),
                name: "Team".to_string(),
                description: None,
                owner_is_user: true,
                manager_id: "mgr".to_string(),
            },
            members: members.clone(),
            edges: edges.clone(),
            tasks: vec![TeamBriefTask {
                id: "task".to_string(),
                title: "Work".to_string(),
                status: "running".to_string(),
                assignee_id: "a".to_string(),
                card: None,
                parent_todo_id: None,
                queue: None,
            }],
            todos: vec![TeamBriefTodo {
                id: "todo".to_string(),
                title: "Goal".to_string(),
                status: "todo".to_string(),
                parent_todo_id: None,
            }],
            workflow_mermaid: "flowchart LR\n  mgr --> a".to_string(),
            workflow_node_ids: [("mgr", "mgr"), ("a", "a"), ("b", "b"), ("c", "c")]
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
            validation_issues: vec![],
            constraints: TeamBriefConstraints {
                max_delegation_depth: 3,
                execution_mode: "autonomous".to_string(),
                approval_required: true,
            },
        });

        assert_eq!(brief.team.id, "team");
        assert_eq!(brief.team.manager_id, "mgr");
        assert_eq!(brief.team.owner_is_user, true);
        assert_eq!(
            brief
                .members
                .iter()
                .map(|m| m.id.clone())
                .collect::<Vec<_>>(),
            vec!["mgr", "a", "b", "c"]
        );
        assert_eq!(
            brief
                .members
                .iter()
                .find(|m| m.id == "mgr")
                .unwrap()
                .instructions
                .as_deref(),
            Some("Plan the team's work and hand tasks out.")
        );
        assert_eq!(brief.tasks.len(), 1);
        assert_eq!(brief.todos.len(), 1);
        assert_eq!(brief.constraints.approval_required, true);
        assert_eq!(
            brief.workflow_node_ids,
            [("mgr", "mgr"), ("a", "a"), ("b", "b"), ("c", "c")]
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<HashMap<_, _>>()
        );
        let mut expected: HashMap<String, Vec<String>> = HashMap::new();
        expected.insert(
            "mgr".to_string(),
            vec!["a".to_string(), "b".to_string(), "c".to_string()],
        );
        expected.insert(
            "a".to_string(),
            vec!["mgr".to_string(), "b".to_string(), "c".to_string()],
        );
        expected.insert("b".to_string(), vec!["mgr".to_string(), "a".to_string()]);
        expected.insert("c".to_string(), vec!["a".to_string()]);
        assert_eq!(brief.allowed_contacts, expected);
    }

    #[test]
    fn accepts_valid_plan() {
        let result = validate(
            vec![
                default_plan_item("schema", "Design schema", "a"),
                TaskPlanItem {
                    key: "api".to_string(),
                    title: "Build API".to_string(),
                    description: None,
                    assignee_id: "a".to_string(),
                    priority: TaskPriority::Medium,
                    expected_output: None,
                    depends_on: Some(vec!["schema".to_string()]),
                    parent_todo_id: None,
                },
            ],
            Some("mgr"),
        );
        assert_eq!(result.ok, true);
        assert_eq!(result.issues.len(), 0);
    }

    #[test]
    fn rejects_empty_plan() {
        let issues = validate(vec![], Some("mgr"))
            .issues
            .iter()
            .map(|i| i.code.clone())
            .collect::<Vec<_>>();
        assert_eq!(issues, vec![TaskPlanIssueCode::EmptyPlan]);
    }

    #[test]
    fn rejects_unknown_members_and_missing_titles_or_assignees() {
        let issues = validate(
            vec![
                TaskPlanItem {
                    key: "one".to_string(),
                    title: "Implement it".to_string(),
                    description: None,
                    assignee_id: "stranger".to_string(),
                    priority: TaskPriority::Medium,
                    expected_output: None,
                    depends_on: None,
                    parent_todo_id: None,
                },
                TaskPlanItem {
                    key: "two".to_string(),
                    title: "  ".to_string(),
                    description: None,
                    assignee_id: "a".to_string(),
                    priority: TaskPriority::Medium,
                    expected_output: None,
                    depends_on: None,
                    parent_todo_id: None,
                },
                TaskPlanItem {
                    key: "three".to_string(),
                    title: "Implement it".to_string(),
                    description: None,
                    assignee_id: " ".to_string(),
                    priority: TaskPriority::Medium,
                    expected_output: None,
                    depends_on: None,
                    parent_todo_id: None,
                },
            ],
            Some("mgr"),
        )
        .issues
        .iter()
        .map(|i| i.code.clone())
        .collect::<Vec<_>>();
        assert!(issues.contains(&TaskPlanIssueCode::UnknownMember));
        assert!(issues.contains(&TaskPlanIssueCode::MissingTitle));
        assert!(issues.contains(&TaskPlanIssueCode::MissingAssignee));
    }

    #[test]
    fn rejects_assignee_caller_may_not_contact() {
        let result = validate(
            vec![TaskPlanItem {
                key: "t1".to_string(),
                title: "Implement it".to_string(),
                description: None,
                assignee_id: "b".to_string(),
                priority: TaskPriority::Medium,
                expected_output: None,
                depends_on: None,
                parent_todo_id: None,
            }],
            Some("c"),
        );
        assert_eq!(result.ok, false);
        assert!(
            result
                .issues
                .iter()
                .any(|i| i.code == TaskPlanIssueCode::UnauthorizedAssignee)
        );
        assert_eq!(
            validate(
                vec![TaskPlanItem {
                    key: "t1".to_string(),
                    title: "Implement it".to_string(),
                    description: None,
                    assignee_id: "b".to_string(),
                    priority: TaskPriority::Medium,
                    expected_output: None,
                    depends_on: None,
                    parent_todo_id: None,
                }],
                Some("mgr")
            )
            .ok,
            true
        );
        assert_eq!(
            validate(
                vec![TaskPlanItem {
                    key: "t1".to_string(),
                    title: "Implement it".to_string(),
                    description: None,
                    assignee_id: "b".to_string(),
                    priority: TaskPriority::Medium,
                    expected_output: None,
                    depends_on: None,
                    parent_todo_id: None,
                }],
                None
            )
            .ok,
            true
        );
    }

    #[test]
    fn rejects_duplicate_keys_and_unknown_and_self_dependencies() {
        let issues = validate(
            vec![
                default_plan_item("same", "Implement it", "a"),
                default_plan_item("same", "Implement it", "a"),
                TaskPlanItem {
                    key: "dep".to_string(),
                    title: "Implement it".to_string(),
                    description: None,
                    assignee_id: "a".to_string(),
                    priority: TaskPriority::Medium,
                    expected_output: None,
                    depends_on: Some(vec!["missing".to_string()]),
                    parent_todo_id: None,
                },
                TaskPlanItem {
                    key: "self".to_string(),
                    title: "Implement it".to_string(),
                    description: None,
                    assignee_id: "a".to_string(),
                    priority: TaskPriority::Medium,
                    expected_output: None,
                    depends_on: Some(vec!["self".to_string()]),
                    parent_todo_id: None,
                },
            ],
            Some("mgr"),
        )
        .issues
        .iter()
        .map(|i| i.code.clone())
        .collect::<Vec<_>>();
        assert!(issues.contains(&TaskPlanIssueCode::DuplicateKey));
        assert!(issues.contains(&TaskPlanIssueCode::UnknownDependency));
        assert!(issues.contains(&TaskPlanIssueCode::SelfDependency));
    }

    #[test]
    fn rejects_dependency_cycle() {
        let result = validate(
            vec![
                TaskPlanItem {
                    key: "one".to_string(),
                    title: "Implement it".to_string(),
                    description: None,
                    assignee_id: "a".to_string(),
                    priority: TaskPriority::Medium,
                    expected_output: None,
                    depends_on: Some(vec!["two".to_string()]),
                    parent_todo_id: None,
                },
                TaskPlanItem {
                    key: "two".to_string(),
                    title: "Implement it".to_string(),
                    description: None,
                    assignee_id: "a".to_string(),
                    priority: TaskPriority::Medium,
                    expected_output: None,
                    depends_on: Some(vec!["one".to_string()]),
                    parent_todo_id: None,
                },
            ],
            Some("mgr"),
        );
        assert!(
            result
                .issues
                .iter()
                .any(|i| i.code == TaskPlanIssueCode::Cycle)
        );
    }

    #[test]
    fn enforces_delegation_depth_limit() {
        let chain = vec![
            default_plan_item("one", "Implement it", "a"),
            TaskPlanItem {
                key: "two".to_string(),
                title: "Implement it".to_string(),
                description: None,
                assignee_id: "a".to_string(),
                priority: TaskPriority::Medium,
                expected_output: None,
                depends_on: Some(vec!["one".to_string()]),
                parent_todo_id: None,
            },
            TaskPlanItem {
                key: "three".to_string(),
                title: "Implement it".to_string(),
                description: None,
                assignee_id: "a".to_string(),
                priority: TaskPriority::Medium,
                expected_output: None,
                depends_on: Some(vec!["two".to_string()]),
                parent_todo_id: None,
            },
        ];
        let result_depth_2 = validate_task_plan(ValidateTaskPlanInput {
            plan: chain.clone(),
            members: test_members(),
            edges: test_edges(),
            manager_id: "mgr".to_string(),
            caller_member_id: Some("mgr".to_string()),
            max_delegation_depth: 2,
        });
        assert!(
            result_depth_2
                .issues
                .iter()
                .any(|i| i.code == TaskPlanIssueCode::DepthExceeded)
        );

        let result_depth_3 = validate_task_plan(ValidateTaskPlanInput {
            plan: chain,
            members: test_members(),
            edges: test_edges(),
            manager_id: "mgr".to_string(),
            caller_member_id: Some("mgr".to_string()),
            max_delegation_depth: 3,
        });
        assert_eq!(result_depth_3.ok, true);
    }

    #[test]
    fn rejects_unknown_priority() {
        // Since TaskPriority is enum, we can't easily create unknown priority without unsafe
        // But we can test that valid priorities are accepted - the TS test uses cast to invalid
        // We will test that all valid priorities pass
        for priority in [
            TaskPriority::Low,
            TaskPriority::Medium,
            TaskPriority::High,
            TaskPriority::Critical,
        ] {
            let result = validate(
                vec![TaskPlanItem {
                    key: "t1".to_string(),
                    title: "Implement it".to_string(),
                    description: None,
                    assignee_id: "a".to_string(),
                    priority,
                    expected_output: None,
                    depends_on: None,
                    parent_todo_id: None,
                }],
                Some("mgr"),
            );
            assert_eq!(result.ok, true);
        }
    }
}
