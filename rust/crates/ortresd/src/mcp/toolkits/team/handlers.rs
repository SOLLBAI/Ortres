//! Port of `apps/server/src/mcp/toolkits/team/handlers.ts`. The team chat runs in the web app:
//! tools that start or stop work only answer whether a call will go through, and the team chat
//! applies it when the caller's turn ends. The queue tools change the board at once.

use std::collections::{HashMap, HashSet};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_shared::js_json;
use ortres_shared::js_text::js_trim;
use ortres_shared::team_planning::{TaskPlanItem, TaskPriority, TeamBrief};
use ortres_shared::team_runtime::mentions::{USER, mentioned_names};
use ortres_shared::team_runtime::requests::stopped_task_ids;
use ortres_shared::team_runtime::stamp::Stamp;
use ortres_shared::team_runtime::state::parse as parse_team_state;
use ortres_shared::team_runtime::task_cards::number_cards;
use ortres_shared::team_runtime::task_queue::{QueueChange, apply_queue_ops};
use ortres_shared::team_runtime::turn::{BOARD_UPDATED, QueueOp, asked_ops};
use ortres_shared::team_runtime::words::shown;
use ortres_shared::team_work::{
    find_team_message_by_ref, is_cancel_only_task, team_send_line_tasks,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use super::host::ServerTeamHost;
use crate::mcp::mcp_invocation_context::{McpInvocationScope, OrchestratorMcpFailure};
use crate::mcp::mcp_tool_access::{Access, check_here};
use crate::mcp::thread_access::{ThreadAccessReads, read_caller, unavailable};
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};
use crate::team_document::board_and_rules::{
    add_refusal, move_refusal, remove_refusal, rule_add_refusal, rule_remove_refusal,
    rule_update_refusal, running_handoff_task, unknown_member_refusal,
};
use crate::team_document::build_member_brief::{
    PlanTasksInput, add_tasks_to_document, apply_workflow_preview, build_member_brief, plan_tasks,
    preview_workflow, upsert_proposal,
};
use crate::team_document::issue_references::{quoted_issue_references, quoted_title_matches};
use crate::team_document::live_work::{is_live_shell, members_to_check, without_member};
use crate::team_document::workflow_proposal::{
    cancel_refusal, handoff_duplicate_refusal, handoff_refusal, handoff_target_refusal,
    missing_card_refusal, queue_key_check, reach_of, return_refusal, task_plan_proposal,
    team_workflow_lock_reason, workflow_failure_message, workflow_proposal,
};
use crate::team_document::{
    TeamDocument, TeamDocumentEdge, TeamDocumentGroup, TeamProposal, build_brief, manager_id_of,
    member_for_thread, parse_team_document,
};

/// How often a change of the board is tried again when someone else saved the team first.
const BOARD_TRIES: u32 = 6;

/// Why a tool stops early.
#[derive(Debug)]
pub enum Stop {
    /// Node answers the call. Only before the first write.
    DeferredTool,
    Fail(OrchestratorMcpFailure),
}

impl From<OrchestratorMcpFailure> for Stop {
    fn from(failure: OrchestratorMcpFailure) -> Self {
        Self::Fail(failure)
    }
}

/// What the team tools reach: the thread, workspace, task and issue services.
pub trait TeamHost: ThreadAccessReads {
    /// `TeamWorkspaceService.get`, the whole document.
    fn get_workspace<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, Result<Value, Stop>>;

    /// `TeamWorkspaceService.save`.
    fn save_workspace<'a>(
        &'a self,
        project_id: &'a str,
        state: String,
        revision: Option<String>,
    ) -> BoxFuture<'a, Result<(), Stop>>;

    /// `TaskService.list` of one team; nothing where it fails.
    fn list_tasks<'a>(&'a self, project_id: &'a str, team_id: &'a str)
    -> BoxFuture<'a, Vec<Value>>;

    /// Whether this process can read the project's issue tracker the way Node does.
    fn reads_issues(&self) -> bool;

    /// The title of one issue; `None` where the tracker cannot be read within 10 seconds.
    fn issue_title<'a>(
        &'a self,
        project_id: &'a str,
        key: &'a str,
    ) -> BoxFuture<'a, Option<String>>;

    /// The time now, as `DateTime.formatIso` writes it.
    fn now(&self) -> String;
}

type Answer = Result<Value, Stop>;

fn invalid(message: impl Into<String>) -> Stop {
    Stop::Fail(OrchestratorMcpFailure {
        code: "invalid_request",
        message: message.into(),
    })
}

fn permission_denied() -> Stop {
    Stop::Fail(OrchestratorMcpFailure {
        code: "capability_denied",
        message: "Only the team's manager may plan tasks or change its workflow. Members may read their own team context.".to_string(),
    })
}

/// `Effect.orElseSucceed`: a failure becomes `message`; a call for Node stays one.
fn or_message(result: Result<Option<String>, Stop>, message: &str) -> Result<Option<String>, Stop> {
    match result {
        Err(Stop::Fail(_)) => Ok(Some(message.to_string())),
        other => other,
    }
}

fn refuse(refusal: Option<String>) -> Result<(), Stop> {
    refusal.map_or(Ok(()), |message| Err(invalid(message)))
}

struct Caller {
    project_id: String,
    thread_id: String,
}

/// `readCaller`, as far as these tools use it; `None` for a client outside a thread.
async fn caller<H: TeamHost>(host: &H, scope: &McpInvocationScope) -> Result<Option<Caller>, Stop> {
    let caller = read_caller(scope, host).await?;
    let Some(shell) = caller.shell else {
        return Ok(None);
    };
    let text = |key: &str| shell.get(key).and_then(Value::as_str).map(str::to_string);
    let (Some(project_id), Some(thread_id)) = (text("projectId"), text("id")) else {
        return Err(Stop::Fail(unavailable()));
    };
    Ok(Some(Caller {
        project_id,
        thread_id,
    }))
}

/// The stored document: decoded, and as JSON for what a save must keep.
struct Workspace {
    doc: TeamDocument,
    raw: Value,
    revision: Option<String>,
}

/// `store.get` and `parseTeamDocument`. A document Node reads and this cannot decode is Node's.
async fn workspace<H: TeamHost>(host: &H, project_id: &str) -> Result<Option<Workspace>, Stop> {
    let result = host.get_workspace(project_id).await?;
    let revision = result
        .get("revision")
        .and_then(Value::as_str)
        .or_else(|| result.get("updatedAt").and_then(Value::as_str))
        .map(str::to_string);
    let Some(state) = result.get("state").and_then(Value::as_str) else {
        return Ok(None);
    };
    let Ok(raw) = serde_json::from_str::<Value>(state) else {
        return match serde_json::from_str::<serde::de::IgnoredAny>(state) {
            Ok(_) => Err(Stop::DeferredTool),
            Err(_) => Ok(None),
        };
    };
    let parts = ["agents", "edges", "groups", "tasks"];
    if !parts
        .iter()
        .all(|key| raw.get(key).is_some_and(Value::is_array))
    {
        return Ok(None);
    }
    match parse_team_document(Some(state)) {
        Some(doc) => Ok(Some(Workspace { doc, raw, revision })),
        None => Err(Stop::DeferredTool),
    }
}

struct Loaded {
    project_id: String,
    workspace: Workspace,
    group: TeamDocumentGroup,
    member_id: String,
    caller_thread_id: String,
    manager_id: String,
}

/// `loadTeam`: the calling thread's team, or the named team when the caller belongs to it.
async fn load_team<H: TeamHost>(
    host: &H,
    scope: &McpInvocationScope,
    target: &Target,
) -> Result<Loaded, Stop> {
    let Some(caller) = caller(host, scope).await? else {
        return Err(invalid(
            "Team tools run inside a team member's Ortres session.",
        ));
    };
    let project_id = target.project_id.clone().unwrap_or(caller.project_id);
    let Some(workspace) = workspace(host, &project_id).await? else {
        return Err(invalid("This project has no team workspace yet."));
    };
    let Some((member_id, group)) = member_for_thread(&workspace.doc, &caller.thread_id)
        .map(|(agent, group)| (agent.id.clone(), group.clone()))
    else {
        return Err(invalid("This session is not a member of a team."));
    };
    if target
        .team_id
        .as_ref()
        .is_some_and(|team_id| *team_id != group.id)
    {
        return Err(invalid("This session is not a member of that team."));
    }
    let Some(manager_id) = manager_id_of(&group).filter(|id| !id.is_empty()) else {
        return Err(invalid("This team has no manager."));
    };
    Ok(Loaded {
        project_id,
        workspace,
        group,
        member_id,
        caller_thread_id: caller.thread_id,
        manager_id,
    })
}

async fn save_team<H: TeamHost>(
    host: &H,
    project_id: &str,
    raw: &Value,
    revision: Option<String>,
) -> Result<(), Stop> {
    let state = js_json::stringify(raw).map_err(|error| {
        tracing::error!("The team document could not be written: {error}");
        Stop::Fail(unavailable())
    })?;
    host.save_workspace(project_id, state, revision).await
}

fn list_mut<'a>(raw: &'a mut Value, key: &str) -> Option<&'a mut Vec<Value>> {
    let object = raw.as_object_mut()?;
    let list = object.entry(key).or_insert_with(|| json!([]));
    if list.is_null() {
        *list = json!([]);
    }
    list.as_array_mut()
}

fn set_updated_at(raw: &mut Value, at: &str) {
    if let Some(object) = raw.as_object_mut() {
        object.insert("updatedAt".to_string(), json!(at));
    }
}

fn encoded(value: impl serde::Serialize) -> Result<Value, Stop> {
    serde_json::to_value(value).map_err(|error| {
        tracing::error!("A team tool's answer could not be encoded: {error}");
        Stop::Fail(unavailable())
    })
}

fn summarize_proposals(doc: &TeamDocument) -> Vec<Value> {
    doc.proposals
        .iter()
        .flatten()
        .map(|proposal| {
            let (kind, id, summary, created_at, created_by) = match proposal {
                TeamProposal::Tasks {
                    id,
                    summary,
                    created_at,
                    created_by,
                    ..
                } => ("tasks", id, summary, created_at, created_by),
                TeamProposal::Workflow {
                    id,
                    summary,
                    created_at,
                    created_by,
                    ..
                } => ("workflow", id, summary, created_at, created_by),
            };
            json!({
                "id": id,
                "kind": kind,
                "summary": summary,
                "createdAt": created_at,
                "createdBy": created_by,
            })
        })
        .collect()
}

async fn team_todos<H: TeamHost>(host: &H, project_id: &str, team_id: &str) -> Vec<Value> {
    host.list_tasks(project_id, team_id)
        .await
        .iter()
        .map(|task| {
            let mut todo = Map::new();
            for (from, to) in [
                ("id", "id"),
                ("title", "title"),
                ("status", "status"),
                ("parentTaskId", "parentTodoId"),
            ] {
                if let Some(value) = task.get(from) {
                    todo.insert(to.to_string(), value.clone());
                }
            }
            Value::Object(todo)
        })
        .collect()
}

/// The manager's `TeamContextResult`, its maps in the members' order.
fn manager_context(brief: TeamBrief, todos: Vec<Value>, doc: &TeamDocument) -> Answer {
    let mut allowed = Map::new();
    let mut node_ids = Map::new();
    for member in &brief.members {
        if let Some(contacts) = brief.allowed_contacts.get(&member.id) {
            allowed.insert(member.id.clone(), json!(contacts));
        }
        if let Some(node) = brief.workflow_node_ids.get(&member.id) {
            node_ids.insert(member.id.clone(), json!(node));
        }
    }
    Ok(json!({
        "role": "manager",
        "team": encoded(&brief.team)?,
        "managerId": brief.team.manager_id,
        "members": encoded(&brief.members)?,
        "edges": encoded(&brief.edges)?,
        "allowedContacts": allowed,
        "tasks": encoded(&brief.tasks)?,
        "todos": todos,
        "workflowMermaid": brief.workflow_mermaid,
        "workflowNodeIds": node_ids,
        "validationIssues": brief.validation_issues,
        "constraints": encoded(&brief.constraints)?,
        "proposals": summarize_proposals(doc),
    }))
}

async fn context<H: TeamHost>(host: &H, scope: &McpInvocationScope, target: Target) -> Answer {
    let loaded = load_team(host, scope, &target).await?;
    let todos = team_todos(host, &loaded.project_id, &loaded.group.id).await;
    let doc = &loaded.workspace.doc;
    if loaded.member_id == loaded.manager_id {
        let brief = build_brief(doc, &loaded.group, &[]);
        return manager_context(brief, todos, doc);
    }
    let Some(own) = build_member_brief(doc, &loaded.group, &loaded.member_id) else {
        return Err(invalid("This session is not a member of a team."));
    };
    Ok(json!({
        "role": "member",
        "team": own["team"],
        "managerId": loaded.manager_id,
        "allowedContacts": own["allowedContacts"],
        "contacts": own["contacts"],
        "member": own["member"],
        "tasks": own["tasks"],
    }))
}

async fn plan<H: TeamHost>(host: &H, scope: &McpInvocationScope, input: Plan) -> Answer {
    let loaded = load_team(host, scope, &input.target).await?;
    if loaded.member_id != loaded.manager_id {
        return Err(permission_denied());
    }
    let at = host.now();
    let Workspace {
        doc,
        mut raw,
        revision,
    } = loaded.workspace;
    let planned = plan_tasks(&PlanTasksInput {
        doc: &doc,
        group: &loaded.group,
        caller_member_id: &loaded.member_id,
        goal: &input.goal,
        plan: &input.tasks,
        at: &at,
    });
    if !planned.ok {
        let messages: Vec<&str> = planned
            .issues
            .iter()
            .map(|issue| issue.message.as_str())
            .collect();
        return Err(invalid(messages.join(" ")));
    }
    let unchanged = json!({ "status": "unchanged", "taskIds": [], "summary": planned.summary });
    if planned.tasks.is_empty() {
        return Ok(unchanged);
    }
    if loaded.group.require_approval == Some(true) {
        let proposal = task_plan_proposal(
            &loaded.group,
            &loaded.manager_id,
            &input.goal,
            &planned.tasks,
            &planned.signature,
            &at,
        );
        let answer = json!({
            "status": "pending_approval",
            "taskIds": [],
            "summary": proposal.summary,
            "proposalId": proposal.id,
        });
        let value = encoded(&proposal)?;
        let (_, existing) = upsert_proposal(&doc, proposal.into(), &at);
        if !existing {
            if let Some(list) = list_mut(&mut raw, "proposals") {
                list.push(value);
            }
            set_updated_at(&mut raw, &at);
        }
        save_team(host, &loaded.project_id, &raw, revision).await?;
        return Ok(answer);
    }
    let next = add_tasks_to_document(&doc, &planned.tasks, &at);
    let added = encoded(&next.tasks[doc.tasks.len()..])?;
    if let (Some(list), Value::Array(added)) = (list_mut(&mut raw, "tasks"), added) {
        list.extend(added);
    }
    set_updated_at(&mut raw, &at);
    save_team(host, &loaded.project_id, &raw, revision).await?;
    let ids: Vec<&str> = planned.tasks.iter().map(|task| task.id.as_str()).collect();
    Ok(json!({ "status": "created", "taskIds": ids, "summary": planned.summary }))
}

fn edge_summary(edge: &TeamDocumentEdge) -> Value {
    let mut summary = Map::new();
    summary.insert("id".into(), json!(edge.id));
    summary.insert("source".into(), json!(edge.source));
    summary.insert("target".into(), json!(edge.target));
    summary.insert("kind".into(), json!(edge.kind.as_str()));
    summary.insert("condition".into(), json!(edge.condition.as_str()));
    if let Some(max_loops) = edge.max_loops {
        summary.insert("maxLoops".into(), json!(max_loops));
    }
    if let Some(label) = &edge.label {
        summary.insert("label".into(), json!(label));
    }
    Value::Object(summary)
}

async fn design<H: TeamHost>(host: &H, scope: &McpInvocationScope, input: Workflow) -> Answer {
    let loaded = load_team(host, scope, &input.target).await?;
    if loaded.member_id != loaded.manager_id {
        return Err(permission_denied());
    }
    let doc = &loaded.workspace.doc;
    let preview = preview_workflow(doc, &loaded.group, &input.mermaid);
    let members: Vec<Value> = doc
        .agents
        .iter()
        .filter(|agent| agent.group_id.as_deref() == Some(loaded.group.id.as_str()))
        .map(|agent| json!({ "id": agent.id, "name": agent.name }))
        .collect();
    Ok(json!({
        "ok": preview.ok,
        "issues": preview.issues,
        "warnings": preview.warnings,
        "mermaid": preview.mermaid,
        "edges": preview.edges.iter().map(edge_summary).collect::<Vec<_>>(),
        "members": members,
    }))
}

/// `liveWorkingMemberIds`: members whose session is running or waits on the user.
async fn live_working_member_ids<H: TeamHost>(
    host: &H,
    doc: &TeamDocument,
    group_id: &str,
    except_thread_id: &str,
) -> HashSet<String> {
    let mut working = HashSet::new();
    for (member, thread_id) in members_to_check(doc, group_id, except_thread_id) {
        let shell = host.get_thread_shell(thread_id).await.ok().flatten();
        if shell.as_ref().is_some_and(is_live_shell) {
            working.insert(member.id.clone());
        }
    }
    working
}

/// Everything a link carries, so a changed condition or loop cap counts as a change.
fn edge_key(edge: &TeamDocumentEdge) -> String {
    let max_loops = edge
        .max_loops
        .map_or_else(String::new, |loops| loops.to_string());
    format!(
        "{}>{}>{}>{}>{max_loops}>{}",
        edge.source,
        edge.target,
        edge.kind.as_str(),
        edge.condition.as_str(),
        edge.label.as_deref().unwrap_or_default()
    )
}

async fn apply<H: TeamHost>(host: &H, scope: &McpInvocationScope, input: Workflow) -> Answer {
    let loaded = load_team(host, scope, &input.target).await?;
    if loaded.member_id != loaded.manager_id {
        return Err(permission_denied());
    }
    let group = &loaded.group;
    let Workspace {
        doc,
        mut raw,
        revision,
    } = loaded.workspace;
    let live = live_working_member_ids(host, &doc, &group.id, &loaded.caller_thread_id).await;
    // The manager can only call this inside its own turn, so its own run never locks the team;
    // any other member still working does.
    refuse(team_workflow_lock_reason(
        &without_member(&doc, &loaded.manager_id),
        &group.id,
        &live,
    ))?;
    let preview = preview_workflow(&doc, group, &input.mermaid);
    if !preview.ok {
        return Err(invalid(workflow_failure_message(&preview)));
    }
    let at = host.now();
    let members: Vec<_> = doc
        .agents
        .iter()
        .filter(|agent| agent.group_id.as_deref() == Some(group.id.as_str()))
        .cloned()
        .collect();
    if group.require_approval == Some(true) {
        let proposal = workflow_proposal(group, &loaded.manager_id, &members, &preview, &at);
        let answer = json!({
            "status": "pending_approval",
            "summary": proposal.summary,
            "proposalId": proposal.id,
            "issues": preview.issues,
            "warnings": preview.warnings,
            "mermaid": preview.mermaid,
        });
        let value = encoded(&proposal)?;
        let (_, existing) = upsert_proposal(&doc, proposal.into(), &at);
        if !existing {
            if let Some(list) = list_mut(&mut raw, "proposals") {
                list.push(value);
            }
            set_updated_at(&mut raw, &at);
        }
        save_team(host, &loaded.project_id, &raw, revision).await?;
        return Ok(answer);
    }
    let member_ids: HashSet<&str> = members.iter().map(|member| member.id.as_str()).collect();
    let in_team =
        |source: &str, target: &str| member_ids.contains(source) && member_ids.contains(target);
    let mut current: Vec<String> = doc
        .edges
        .iter()
        .filter(|edge| in_team(&edge.source, &edge.target))
        .map(edge_key)
        .collect();
    current.sort();
    let mut next: Vec<String> = preview.edges.iter().map(edge_key).collect();
    next.sort();
    let members_match = preview.agents.iter().all(|next| {
        doc.agents
            .iter()
            .find(|agent| agent.id == next.id)
            .is_some_and(|agent| {
                agent.parent_id == next.parent_id
                    && agent.x == next.x
                    && agent.y == next.y
                    && next
                        .instructions
                        .as_ref()
                        .is_none_or(|instructions| agent.instructions == *instructions)
            })
    });
    if current == next && members_match {
        return Ok(json!({
            "status": "unchanged",
            "summary": "The workflow already matches that code.",
            "issues": preview.issues,
            "warnings": preview.warnings,
            "mermaid": preview.mermaid,
        }));
    }
    let applied = apply_workflow_preview(&doc, group, &preview, &at);
    for agent in list_mut(&mut raw, "agents").into_iter().flatten() {
        let id = agent.get("id").and_then(Value::as_str);
        let Some(patch) = preview
            .agents
            .iter()
            .find(|patch| Some(patch.id.as_str()) == id)
        else {
            continue;
        };
        let Some(agent) = agent.as_object_mut() else {
            continue;
        };
        agent.insert("parentId".into(), json!(patch.parent_id));
        if let Some(instructions) = &patch.instructions {
            agent.insert("instructions".into(), json!(instructions));
        }
        agent.insert("x".into(), json!(patch.x));
        agent.insert("y".into(), json!(patch.y));
    }
    if let Some(edges) = list_mut(&mut raw, "edges") {
        edges.retain(|edge| {
            let end = |key: &str| edge.get(key).and_then(Value::as_str).unwrap_or_default();
            !in_team(end("source"), end("target"))
        });
        let added = &applied.edges[applied.edges.len() - preview.edges.len()..];
        for edge in added {
            edges.push(encoded(edge)?);
        }
    }
    set_updated_at(&mut raw, &at);
    save_team(host, &loaded.project_id, &raw, revision).await?;
    let prompts = preview
        .agents
        .iter()
        .filter(|agent| {
            agent.instructions.as_ref().is_some_and(|instructions| {
                doc.agents
                    .iter()
                    .find(|member| member.id == agent.id)
                    .map(|member| &member.instructions)
                    != Some(instructions)
            })
        })
        .count();
    let prompted = match prompts {
        0 => String::new(),
        1 => ", 1 member prompt set".to_string(),
        many => format!(", {many} member prompts set"),
    };
    Ok(json!({
        "status": "applied",
        "summary": format!(
            "Workflow applied: {} links, {} members placed{prompted}.",
            preview.edges.len(),
            preview.agents.len()
        ),
        "issues": preview.issues,
        "warnings": preview.warnings,
        "mermaid": preview.mermaid,
    }))
}

const CARDS_WAIT: &str =
    "Cards in To do wait there until you hand them out with team_send `tasks`, or the user does.";

const MANAGER_ONLY: &str = "Only the team manager can queue tasks.";

/// The same rule the web enforces: only the team's manager may change its queue.
async fn queue_refusal<H: TeamHost>(
    host: &H,
    scope: &McpInvocationScope,
) -> Result<Option<String>, Stop> {
    let checked = async {
        let Some(caller) = caller(host, scope).await? else {
            return Ok(Some(MANAGER_ONLY.to_string()));
        };
        let workspace = workspace(host, &caller.project_id).await?;
        let managing = workspace.as_ref().is_some_and(|workspace| {
            member_for_thread(&workspace.doc, &caller.thread_id)
                .is_some_and(|(agent, group)| manager_id_of(group).as_ref() == Some(&agent.id))
        });
        Ok((!managing).then(|| MANAGER_ONLY.to_string()))
    };
    or_message(checked.await, MANAGER_ONLY)
}

struct ManagerTeam {
    doc: TeamDocument,
    group: TeamDocumentGroup,
}

/// The manager's team, for calls that check cards; the failure says why the call did nothing.
async fn manager_team<H: TeamHost>(
    host: &H,
    scope: &McpInvocationScope,
) -> Result<ManagerTeam, Stop> {
    refuse(queue_refusal(host, scope).await?)?;
    let loaded = load_team(host, scope, &Target::default()).await?;
    Ok(ManagerTeam {
        doc: loaded.workspace.doc,
        group: loaded.group,
    })
}

/// A card a call made, or the card its work joined.
struct MadeCard {
    key: String,
    number: u64,
    joined: bool,
}

/// What a queue tool did to the board.
#[derive(Default)]
struct BoardChange {
    made: Vec<MadeCard>,
    /// What could not be done, for the manager.
    notes: Vec<String>,
}

impl BoardChange {
    fn answer(&self, what: &str) -> Value {
        let mut message = vec![what, BOARD_UPDATED];
        message.extend(self.notes.iter().map(String::as_str));
        json!({ "message": message.join(" ") })
    }
}

/// Makes the changes in the stored team, with the rules the board itself follows. `None` for the
/// document when nothing changed.
fn changed_board(
    loaded: &Loaded,
    ops: &[QueueOp],
    at: &str,
) -> Result<(BoardChange, Option<Value>), Stop> {
    let unreadable = |_| Stop::Fail(unavailable());
    let raw = js_json::stringify(&loaded.workspace.raw).map_err(unreadable)?;
    let mut state =
        parse_team_state(&raw, &loaded.project_id).ok_or_else(|| Stop::Fail(unavailable()))?;
    let (group_id, manager_id) = (loaded.group.id.as_str(), loaded.manager_id.as_str());
    let request = state.group_requests.iter().rfind(|request| {
        request.is_running() && request.group_id == group_id && request.agent_id == manager_id
    });
    let parent = request.and_then(|request| request.handoff_task_id.clone());
    let depth = request.and_then(|request| request.depth).unwrap_or(0) + 1;
    let change = QueueChange {
        group_id,
        manager_id,
        parent_task_id: parent.as_deref(),
        depth,
        handoff_limit: state
            .group(group_id)
            .map(|group| state.handoff_limit(group)),
        stopped_task_ids: stopped_task_ids(&state),
        by_user: false,
    };
    let before = state.tasks.clone();
    let mut ids = || uuid::Uuid::new_v4().to_string();
    let mut stamp = Stamp { at, ids: &mut ids };
    let notes = apply_queue_ops(&mut state, &change, ops, &mut stamp).notes;
    number_cards(&mut state);
    let known: HashSet<&str> = before.iter().map(|task| task.id.as_str()).collect();
    let made = state
        .tasks
        .iter()
        .filter(|task| !known.contains(task.id.as_str()))
        .filter_map(|task| {
            let number = task.card?;
            Some(MadeCard {
                key: task.queue.as_ref()?.key.clone(),
                number,
                joined: before.iter().any(|other| other.card == Some(number)),
            })
        })
        .collect();
    let done = BoardChange {
        made,
        notes: notes.iter().map(|note| shown(note).to_owned()).collect(),
    };
    if state.tasks == before {
        return Ok((done, None));
    }
    at.clone_into(&mut state.updated_at);
    Ok((done, Some(encoded(&state)?)))
}

/// Changes the board now, so the manager and the user see it while the turn still runs. The
/// failure says why nothing changed.
async fn change_board<H: TeamHost>(
    host: &H,
    scope: &McpInvocationScope,
    ops: &[QueueOp],
) -> Result<BoardChange, Stop> {
    let mut refused: Option<(Option<String>, Stop)> = None;
    for _ in 0..BOARD_TRIES {
        let loaded = load_team(host, scope, &Target::default()).await?;
        let revision = loaded.workspace.revision.clone();
        // Nobody saved in between, so the same save would fail again.
        if let Some((_, stop)) = refused.take_if(|(tried, _)| *tried == revision) {
            return Err(stop);
        }
        let (done, changed) = changed_board(&loaded, ops, &host.now())?;
        let Some(raw) = changed else {
            return if done.notes.is_empty() {
                Ok(done)
            } else {
                Err(invalid(done.notes.join(" ")))
            };
        };
        match save_team(host, &loaded.project_id, &raw, revision.clone()).await {
            Ok(()) => return Ok(done),
            Err(Stop::Fail(failure)) => refused = Some((revision, Stop::Fail(failure))),
            Err(stop) => return Err(stop),
        }
    }
    Err(refused.map_or_else(|| Stop::Fail(unavailable()), |(_, stop)| stop))
}

/// A refusal when a task names an issue number with a title that belongs to another issue, read
/// from the project's tracker. Nothing is refused when the tracker cannot be read. `tasks` are
/// `(to, task)` pairs.
async fn issue_mix_up_refusal<H: TeamHost>(
    host: &H,
    scope: &McpInvocationScope,
    tasks: &[(Option<String>, String)],
) -> Result<Option<String>, Stop> {
    let project_id = match caller(host, scope).await {
        Ok(Some(caller)) => caller.project_id,
        Ok(None) | Err(Stop::Fail(_)) => return Ok(None),
        Err(Stop::DeferredTool) => return Err(Stop::DeferredTool),
    };
    let references: Vec<_> = tasks
        .iter()
        .map(|(to, task)| (to, quoted_issue_references(task)))
        .collect();
    if references.iter().all(|(_, found)| found.is_empty()) {
        return Ok(None);
    }
    if !host.reads_issues() {
        return Ok(None);
    }
    let mut titles: HashMap<String, Option<String>> = HashMap::new();
    for (to, found) in references {
        for reference in found {
            if !titles.contains_key(&reference.key) {
                let title = host.issue_title(&project_id, &reference.key).await;
                titles.insert(reference.key.clone(), title);
            }
            let Some(Some(actual)) = titles.get(&reference.key) else {
                continue;
            };
            if quoted_title_matches(&reference.quoted_title, actual) {
                continue;
            }
            let who = match to.as_deref() {
                None | Some("") => "a task".to_string(),
                Some(to) => format!("the task for {to}"),
            };
            let key = &reference.key;
            return Ok(Some(format!(
                "Nothing in this call went out: {who} names issue #{key} as \"{}\", but #{key} is \"{actual}\". Read the issues you hand out (read_issue or list_issues) and give each task the number and title the tracker shows, written as #N: 'title', then call again. If that text is not meant as the title, put no quote right after the number.",
                reference.quoted_title
            )));
        }
    }
    Ok(None)
}

async fn queue_add<H: TeamHost>(
    host: &H,
    scope: &McpInvocationScope,
    input: QueueAdd,
    ops: &[QueueOp],
) -> Answer {
    let team = manager_team(host, scope).await?;
    let tasks: Vec<(Option<String>, String)> = input
        .tasks
        .iter()
        .map(|entry| {
            let to = entry.to.as_ref().map(|to| to.join(", "));
            (to, entry.task.clone())
        })
        .collect();
    if let Some((_, task)) = tasks.iter().find(|(_, task)| is_cancel_only_task(task)) {
        return Err(invalid(format!(
            "Not queued: \"{task}\" only cancels or stops work, so queuing it would hand a member a task that tells them to stop. Nothing was queued. To stop a run now, use team_cancel; to drop a waiting entry, use team_queue_remove. Queue only new work."
        )));
    }
    refuse(issue_mix_up_refusal(host, scope, &tasks).await?)?;
    let keys: Vec<&str> = input.tasks.iter().map(|entry| entry.key.as_str()).collect();
    refuse(add_refusal(&team.doc, &team.group, &keys))?;
    let done = change_board(host, scope, ops).await?;
    if done.made.is_empty() {
        return Err(invalid(done.notes.join(" ")));
    }
    let new = || done.made.iter().filter(|card| !card.joined);
    let head = match (new().next(), new().next_back()) {
        (Some(first), Some(last)) if first.number != last.number => {
            format!("Cards #{} to #{}. ", first.number, last.number)
        }
        (Some(card), _) => format!("Card #{}. ", card.number),
        _ => String::new(),
    };
    let cards: Vec<String> = (done.made.iter())
        .map(|card| {
            let verb = if card.joined { "goes on" } else { "is" };
            format!("\"{}\" {verb} card #{}", card.key, card.number)
        })
        .collect();
    Ok(done.answer(&format!(
        "{head}{}. They are in To do now, and you can use these numbers in this same turn. {CARDS_WAIT}",
        cards.join(", ")
    )))
}

fn card_names(cards: &[u64]) -> String {
    cards
        .iter()
        .map(|card| format!("card #{card}"))
        .collect::<Vec<_>>()
        .join(", ")
}

async fn queue_move<H: TeamHost>(
    host: &H,
    scope: &McpInvocationScope,
    input: QueueMove,
    ops: &[QueueOp],
) -> Answer {
    let team = manager_team(host, scope).await?;
    if input.position.is_some() && input.before.is_some() {
        return Err(invalid(
            "Nothing was moved: give `position` or `before`, not both.",
        ));
    }
    if input
        .before
        .is_some_and(|before| input.cards.contains(&before))
    {
        return Err(invalid(
            "Nothing was moved: a card cannot go before itself.",
        ));
    }
    let mut named = input.cards.clone();
    named.extend(input.before);
    refuse(move_refusal(&team.doc, &team.group, &named))?;
    let done = change_board(host, scope, ops).await?;
    let place = match input.before {
        None => format!("to number {} in To do", input.position.unwrap_or(1)),
        Some(before) => format!("before card #{before}"),
    };
    Ok(done.answer(&format!(
        "{} moved {place}; the other cards renumbered themselves.",
        card_names(&input.cards)
    )))
}

/// `keyedQueue`: `team_queue_edit` and `team_queue_send` name waiting tasks by key. A key a member
/// already took refuses the whole call. `entries` are `(key, send_to)` pairs; the answer is what
/// the manager should know about them.
async fn check_keys<H: TeamHost>(
    host: &H,
    scope: &McpInvocationScope,
    entries: &[(&str, Option<&str>)],
) -> Result<Vec<String>, Stop> {
    refuse(queue_refusal(host, scope).await?)?;
    let checks = async {
        let Some(caller) = caller(host, scope).await? else {
            return Ok(Vec::new());
        };
        let Some(workspace) = workspace(host, &caller.project_id).await? else {
            return Ok(Vec::new());
        };
        let Some((_, group)) = member_for_thread(&workspace.doc, &caller.thread_id) else {
            return Ok(Vec::new());
        };
        Ok(entries
            .iter()
            .map(|(key, send_to)| queue_key_check(&workspace.doc, group, key, *send_to))
            .collect::<Vec<_>>())
    };
    let checks = match checks.await {
        Ok(checks) => checks,
        Err(Stop::Fail(_)) => Vec::new(),
        Err(Stop::DeferredTool) => return Err(Stop::DeferredTool),
    };
    let refusals: Vec<&str> = checks
        .iter()
        .filter_map(|check| check.refusal.as_deref())
        .collect();
    if !refusals.is_empty() {
        return Err(invalid(refusals.join("\n")));
    }
    Ok(checks
        .into_iter()
        .filter_map(|check| check.warning)
        .collect())
}

async fn queue_edit<H: TeamHost>(
    host: &H,
    scope: &McpInvocationScope,
    input: QueueEdit,
    ops: &[QueueOp],
) -> Answer {
    check_keys(host, scope, &[(&input.key, None)]).await?;
    let done = change_board(host, scope, ops).await?;
    Ok(done.answer(&format!("\"{}\" has changed.", input.key)))
}

/// Why tasks handed out with `tool` would not go out: the checks the `@name:` lines and board
/// cards of `team_send` share. `tasks` are `(to, task)` pairs.
async fn handoff_check<H: TeamHost>(
    host: &H,
    scope: &McpInvocationScope,
    tool: &str,
    tasks: &[(String, String)],
) -> Result<Option<String>, Stop> {
    let checked = async {
        let Some(caller) = caller(host, scope).await? else {
            return Ok(Some(format!(
                "{tool} does nothing outside a team chat, and no tasks were queued."
            )));
        };
        let Some(workspace) = workspace(host, &caller.project_id).await? else {
            return Ok(Some(format!(
                "This project has no team workspace, so {tool} did nothing."
            )));
        };
        let doc = &workspace.doc;
        let Some((agent, group)) = member_for_thread(doc, &caller.thread_id) else {
            return Ok(Some(format!(
                "This session is not a member of a team, so {tool} did nothing."
            )));
        };
        let targets: Vec<&str> = tasks.iter().map(|(to, _)| to.as_str()).collect();
        let pairs: Vec<(&str, &str)> = tasks
            .iter()
            .map(|(to, task)| (to.as_str(), task.as_str()))
            .collect();
        let limited = handoff_refusal(doc, group, &agent.id, &caller.thread_id);
        Ok(limited
            .or_else(|| handoff_target_refusal(doc, group, &agent.id, &targets))
            .or_else(|| handoff_duplicate_refusal(doc, group, &agent.id, &pairs)))
    };
    let unread = format!("{tool} did nothing because the team workspace could not be read.");
    if let Some(refusal) = or_message(checked.await, &unread)? {
        return Ok(Some(refusal));
    }
    let tasks: Vec<(Option<String>, String)> = tasks
        .iter()
        .map(|(to, task)| (Some(to.clone()), task.clone()))
        .collect();
    issue_mix_up_refusal(host, scope, &tasks).await
}

/// The member the calling thread is, with the document it is on; or why `tool` did nothing.
async fn calling_member<H: TeamHost>(
    host: &H,
    scope: &McpInvocationScope,
    tool: &str,
) -> Result<Result<(Caller, Workspace, String, TeamDocumentGroup), String>, Stop> {
    let Some(caller) = caller(host, scope).await? else {
        return Ok(Err(format!("{tool} does nothing outside a team chat.")));
    };
    let workspace = workspace(host, &caller.project_id).await?;
    let found = workspace.and_then(|workspace| {
        let (agent, group) = member_for_thread(&workspace.doc, &caller.thread_id)?;
        let (id, group) = (agent.id.clone(), group.clone());
        Some((workspace, id, group))
    });
    Ok(match found {
        Some((workspace, id, group)) => Ok((caller, workspace, id, group)),
        None => Err(format!(
            "This session is not a member of a team, so {tool} did nothing."
        )),
    })
}

/// Why a `reply` names no message of the team's chat.
fn reply_refusal(doc: &TeamDocument, group_id: &str, reply: &str) -> Option<String> {
    let ids = doc
        .messages
        .as_ref()
        .and_then(|messages| messages.get(group_id))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.get("id").and_then(Value::as_str));
    find_team_message_by_ref(ids, reply).is_none().then(|| {
        format!(
            "Not sent: no message in this team chat has the id {reply}. Copy the id shown in front of the message you answer, or leave `reply` out."
        )
    })
}

async fn send<H: TeamHost>(host: &H, scope: &McpInvocationScope, input: Send) -> Answer {
    let cards = input.tasks.unwrap_or_default();
    // `@name: what to do` lines hand out work, with the rest of the message as a shared brief.
    // Board cards by number go out like `@name: card #N` lines, the message as their brief.
    let given: Vec<(u64, &str)> = cards
        .iter()
        .map(|entry| (entry.card, entry.to.as_str()))
        .collect();
    let mut lines: Vec<(String, String)> = Vec::new();
    let mut told = if input.ask.is_some() {
        " The user is asked. Their answer comes as a new message that starts a turn of yours: do not wait for it or ask again, and go on with what does not depend on it.".to_string()
    } else {
        String::new()
    };
    let checked = async {
        let (_, workspace, member_id, group) =
            match calling_member(host, scope, "team_send").await? {
                Ok(found) => found,
                Err(refusal) => return Ok(Some(refusal)),
            };
        let numbers: Vec<u64> = cards.iter().map(|entry| entry.card).collect();
        let missing = missing_card_refusal(&workspace.doc, &group, "hand", &numbers);
        if missing.is_some() {
            return Ok(missing);
        }
        if let Some(refusal) = (input.reply.as_deref())
            .and_then(|reply| reply_refusal(&workspace.doc, &group.id, reply))
        {
            return Ok(Some(refusal));
        }
        let reach = reach_of(&workspace.doc, &group, &member_id);
        if input.ask.is_some() && !reach.is_manager() {
            return Ok(Some(reach.user_refusal()));
        }
        // A member called "user" from before the name was taken: the manager may mean the user.
        let mut names = reach.members.iter().map(|(_, name)| *name);
        if reach.is_manager()
            && let Some(name) = names.find(|name| js_trim(name).eq_ignore_ascii_case(USER))
            && !mentioned_names(&input.message, &[name]).is_empty()
        {
            told = format!(
                " @{} is a member of this team, so that went to the member; use `ask` to reach the user.",
                js_trim(name)
            );
        }
        if let Some(refusal) = reach.refusal(&input.message, &given) {
            return Ok(Some(refusal));
        }
        let roster: Vec<&str> = reach.members.iter().map(|(_, name)| *name).collect();
        lines = team_send_line_tasks(&input.message, &given, &roster)
            .into_iter()
            // A line for the manager is a report, which it gets also while it is busy.
            .filter(|line| !reach.is_report(&line.to))
            .map(|line| (line.to, line.task))
            .collect();
        Ok(None)
    };
    refuse(or_message(
        checked.await,
        "team_send did nothing because the team workspace could not be read.",
    )?)?;
    let mut tasks = lines;
    tasks.extend(cards.iter().map(|entry| {
        let task = format!("card #{}: {}", entry.card, input.message);
        (entry.to.clone(), task)
    }));
    if !tasks.is_empty() {
        refuse(handoff_check(host, scope, "team_send", &tasks).await?)?;
        let names: Vec<&str> = tasks.iter().map(|(to, _)| to.as_str()).collect();
        return Ok(json!({
            "message": format!(
                "Posted when your turn ends; {} each get their line as a task, with the rest of the message as its brief, and report back to you when done. End your turn unless you have something else for the user.{told}",
                names.join(", ")
            ),
        }));
    }
    Ok(json!({
        "message": format!("Posted to the team chat when your turn ends; every member you mentioned is told. End your turn unless you have more to do.{told}"),
    }))
}

async fn task_return<H: TeamHost>(
    host: &H,
    scope: &McpInvocationScope,
    input: TaskReturn,
) -> Answer {
    if input.task.is_some() && input.cards.len() > 1 {
        return Err(invalid(
            "Nothing was returned: `task` replaces the text of one card, so return that card in a call of its own.",
        ));
    }
    let checked = async {
        let (_, workspace, member_id, group) =
            match calling_member(host, scope, "team_task_return").await? {
                Ok(found) => found,
                Err(refusal) => return Ok(Some(refusal)),
            };
        let names: Vec<&str> = input.to.iter().flatten().map(String::as_str).collect();
        Ok(
            return_refusal(&workspace.doc, &group, &member_id, &input.cards)
                .or_else(|| unknown_member_refusal(&workspace.doc, &group, &names)),
        )
    };
    refuse(or_message(
        checked.await,
        "team_task_return did nothing because the team workspace could not be read.",
    )?)?;
    let new_text = if input.task.is_none() {
        ""
    } else {
        " and its new text"
    };
    Ok(json!({
        "message": format!(
            "{}: when your turn ends, anyone still running on them is stopped. A card stays in Working until its run has really ended, then goes to To do with the work so far{new_text}. There they wait for you: hand them out with team_send `tasks` on a later turn.",
            card_names(&input.cards)
        ),
    }))
}

async fn task_status<H: TeamHost>(
    host: &H,
    scope: &McpInvocationScope,
    input: TaskStatus,
) -> Answer {
    let loaded = load_team(host, scope, &Target::default()).await?;
    if running_handoff_task(&loaded.workspace.doc, &loaded.member_id).is_none() {
        return Err(invalid(
            "Nothing was marked: no team task is handed to you now. Just answer; your reply is posted to the team chat.",
        ));
    }
    Ok(json!({
        "message": format!(
            "Your card is marked {} when your turn ends. Now write your final answer.",
            input.status.as_str()
        ),
    }))
}

async fn cancel<H: TeamHost>(host: &H, scope: &McpInvocationScope, input: Cancel) -> Answer {
    let checked = async {
        let (_, workspace, member_id, group) =
            match calling_member(host, scope, "team_cancel").await? {
                Ok(found) => found,
                Err(refusal) => return Ok(Some(refusal)),
            };
        let targets: Vec<&str> = input.members.iter().map(String::as_str).collect();
        Ok(cancel_refusal(&workspace.doc, &group, &member_id, &targets))
    };
    refuse(or_message(
        checked.await,
        "team_cancel did nothing because the team workspace could not be read.",
    )?)?;
    Ok(json!({
        "message": format!(
            "{}: their sessions are interrupted when your turn ends, and the group is told why. Their cards rest in Working as Stopped with the work so far, and nobody works on them. To have that work done after all, take the card back with team_task_return.",
            input.members.join(", ")
        ),
    }))
}

/// Rules apply to every member, so any member the user asks may add one; the web saves it.
async fn rule_add<H: TeamHost>(host: &H, scope: &McpInvocationScope, input: RuleAdd) -> Answer {
    let loaded = load_team(host, scope, &Target::default()).await?;
    refuse(rule_add_refusal(&loaded.group, &input.rule))?;
    Ok(json!({
        "message": "Added to the team's rules when your turn ends; every member gets it with their next message. The chat shows the user the rule with Undo.",
    }))
}

async fn rule_update<H: TeamHost>(
    host: &H,
    scope: &McpInvocationScope,
    input: RuleUpdate,
) -> Answer {
    let loaded = load_team(host, scope, &Target::default()).await?;
    refuse(rule_update_refusal(
        &loaded.group,
        &input.rule,
        &input.new_rule,
    ))?;
    Ok(json!({
        "message": "The rule changes when your turn ends; every member gets it with their next message. The chat shows the user the change with Undo.",
    }))
}

async fn rule_remove<H: TeamHost>(
    host: &H,
    scope: &McpInvocationScope,
    input: RuleRemove,
) -> Answer {
    let loaded = load_team(host, scope, &Target::default()).await?;
    let rules: Vec<&str> = input.rules.iter().map(String::as_str).collect();
    refuse(rule_remove_refusal(&loaded.group, &rules))?;
    Ok(json!({
        "message": format!(
            "{} rule(s) leave the team's list when your turn ends. The chat shows the user what was removed, with Undo.",
            rules.len()
        ),
    }))
}

async fn queue_remove<H: TeamHost>(
    host: &H,
    scope: &McpInvocationScope,
    input: QueueRemove,
    ops: &[QueueOp],
) -> Answer {
    let team = manager_team(host, scope).await?;
    let keys: Vec<&str> = input.keys.iter().map(String::as_str).collect();
    refuse(remove_refusal(&team.doc, &team.group, &keys))?;
    let done = change_board(host, scope, ops).await?;
    Ok(done.answer(&format!("{} card(s) are off the board.", keys.len())))
}

async fn rule_read<H: TeamHost>(host: &H, scope: &McpInvocationScope, input: RuleRead) -> Answer {
    let loaded = load_team(host, scope, &Target::default()).await?;
    let files = loaded.group.rule_files.unwrap_or_default();
    let wanted = js_trim(&input.file).to_lowercase();
    match files.iter().find(|file| file.name.to_lowercase() == wanted) {
        Some(file) => Ok(json!({ "name": file.name, "content": file.content })),
        None if files.is_empty() => Err(invalid("This team has no rule files.")),
        None => {
            let names: Vec<&str> = files.iter().map(|file| file.name.as_str()).collect();
            Err(invalid(format!(
                "No rule file has that name. The team has: {}.",
                names.join(", ")
            )))
        }
    }
}

/// The arguments, decoded as the tool's schema does; `DeferredTool` where Node would refuse or change
/// them.
fn decode<T: DeserializeOwned + Checked>(arguments: Map<String, Value>) -> Result<T, Stop> {
    if arguments.values().any(Value::is_null) {
        return Err(Stop::DeferredTool);
    }
    let input: T =
        serde_json::from_value(Value::Object(arguments)).map_err(|_| Stop::DeferredTool)?;
    input.check().then_some(input).ok_or(Stop::DeferredTool)
}

/// The checks of a tool's schema that its types do not make.
trait Checked {
    fn check(&self) -> bool;
}

fn text(value: &str, max: usize) -> bool {
    (1..=max).contains(&value.encode_utf16().count())
}

/// `TrimmedNonEmptyString` that decodes to itself.
fn trimmed(value: &str) -> bool {
    !value.is_empty() && js_trim(value) == value
}

fn items<T>(list: &[T], max: usize) -> bool {
    (1..=max).contains(&list.len())
}

fn card(value: u64) -> bool {
    (1..=999_999).contains(&value)
}

fn names(list: &[String]) -> bool {
    list.iter().all(|name| text(name, 200))
}

/// An optional key that is present must have its type: serde alone would read `null` as absent.
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Target {
    #[serde(default, deserialize_with = "present")]
    project_id: Option<String>,
    #[serde(default, deserialize_with = "present")]
    team_id: Option<String>,
}

impl Checked for Target {
    fn check(&self) -> bool {
        self.project_id
            .iter()
            .chain(&self.team_id)
            .all(|id| trimmed(id))
    }
}

struct Plan {
    target: Target,
    goal: String,
    tasks: Vec<TaskPlanItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlanItem {
    key: String,
    title: String,
    #[serde(default, deserialize_with = "present")]
    description: Option<String>,
    assignee_id: String,
    priority: TaskPriority,
    #[serde(default, deserialize_with = "present")]
    expected_output: Option<String>,
    #[serde(default, deserialize_with = "present")]
    depends_on: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    parent_todo_id: Option<String>,
}

// `flatten` does not go with `deny_unknown_fields`, so the target's keys are written out.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlanArguments {
    #[serde(default, deserialize_with = "present")]
    project_id: Option<String>,
    #[serde(default, deserialize_with = "present")]
    team_id: Option<String>,
    goal: String,
    tasks: Vec<PlanItem>,
}

impl Checked for PlanArguments {
    fn check(&self) -> bool {
        let target = self.project_id.iter().chain(&self.team_id);
        target.chain([&self.goal]).all(|id| trimmed(id))
            && !self.tasks.is_empty()
            && self.tasks.iter().all(|task| {
                [&task.key, &task.title, &task.assignee_id]
                    .into_iter()
                    .chain(task.depends_on.iter().flatten())
                    .chain(&task.parent_todo_id)
                    .all(|value| trimmed(value))
            })
    }
}

impl From<PlanArguments> for Plan {
    fn from(input: PlanArguments) -> Self {
        Self {
            target: Target {
                project_id: input.project_id,
                team_id: input.team_id,
            },
            goal: input.goal,
            tasks: input
                .tasks
                .into_iter()
                .map(|task| TaskPlanItem {
                    key: task.key,
                    title: task.title,
                    description: task.description,
                    assignee_id: task.assignee_id,
                    priority: task.priority,
                    expected_output: task.expected_output,
                    depends_on: task.depends_on,
                    parent_todo_id: task.parent_todo_id,
                })
                .collect(),
        }
    }
}

struct Workflow {
    target: Target,
    mermaid: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WorkflowArguments {
    #[serde(default, deserialize_with = "present")]
    project_id: Option<String>,
    #[serde(default, deserialize_with = "present")]
    team_id: Option<String>,
    mermaid: String,
}

impl Checked for WorkflowArguments {
    fn check(&self) -> bool {
        let target = self.project_id.iter().chain(&self.team_id);
        target.chain([&self.mermaid]).all(|value| trimmed(value))
    }
}

impl From<WorkflowArguments> for Workflow {
    fn from(input: WorkflowArguments) -> Self {
        Self {
            target: Target {
                project_id: input.project_id,
                team_id: input.team_id,
            },
            mermaid: input.mermaid,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CardFor {
    card: u64,
    to: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Send {
    message: String,
    #[serde(default, deserialize_with = "present")]
    reply: Option<String>,
    #[serde(default, deserialize_with = "present")]
    tasks: Option<Vec<CardFor>>,
    /// Read by the team chat.
    #[serde(default, deserialize_with = "present", rename = "worktree")]
    _worktree: Option<bool>,
    /// Posted by the team chat.
    #[serde(default, deserialize_with = "present")]
    ask: Option<Question>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Question {
    question: String,
    #[serde(default, deserialize_with = "present")]
    options: Option<Vec<String>>,
}

impl Checked for Send {
    fn check(&self) -> bool {
        text(&self.message, 20_000)
            && self.reply.as_ref().is_none_or(|reply| text(reply, 40))
            && self.tasks.as_ref().is_none_or(|tasks| {
                items(tasks, 20)
                    && tasks
                        .iter()
                        .all(|entry| card(entry.card) && text(&entry.to, 200))
            })
            && self.ask.as_ref().is_none_or(|ask| {
                text(&ask.question, 1_000)
                    && (ask.options.as_ref()).is_none_or(|options| {
                        items(options, 4) && options.iter().all(|option| text(option, 200))
                    })
            })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskReturn {
    cards: Vec<u64>,
    reason: String,
    #[serde(default, deserialize_with = "present")]
    task: Option<String>,
    #[serde(default, deserialize_with = "present")]
    to: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    position: Option<u64>,
}

impl Checked for TaskReturn {
    fn check(&self) -> bool {
        items(&self.cards, 20)
            && self.cards.iter().all(|value| card(*value))
            && text(&self.reason, 500)
            && self.task.as_ref().is_none_or(|task| text(task, 20_000))
            && self.to.as_ref().is_none_or(|to| names(to))
            && self.position.is_none_or(|at| (1..=999).contains(&at))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Stand {
    Done,
    Blocked,
    Working,
}

impl Stand {
    fn as_str(&self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::Blocked => "blocked",
            Self::Working => "working",
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TaskStatus {
    status: Stand,
    #[serde(default, deserialize_with = "present")]
    note: Option<String>,
}

impl Checked for TaskStatus {
    fn check(&self) -> bool {
        self.note.as_ref().is_none_or(|note| text(note, 300))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cancel {
    members: Vec<String>,
    reason: String,
}

impl Checked for Cancel {
    fn check(&self) -> bool {
        items(&self.members, 20) && names(&self.members) && text(&self.reason, 500)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueEntry {
    key: String,
    task: String,
    #[serde(default, deserialize_with = "present")]
    to: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    exclude: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    after: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present", rename = "urgent")]
    _urgent: Option<bool>,
    #[serde(default, deserialize_with = "present", rename = "review")]
    _review: Option<bool>,
    #[serde(default, deserialize_with = "present", rename = "worktree")]
    _worktree: Option<bool>,
}

fn queue_lists(lists: [&Option<Vec<String>>; 2], after: &Option<Vec<String>>) -> bool {
    lists.into_iter().flatten().all(|list| names(list))
        && after.iter().flatten().all(|key| text(key, 80))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueAdd {
    tasks: Vec<QueueEntry>,
}

impl Checked for QueueAdd {
    fn check(&self) -> bool {
        items(&self.tasks, 50)
            && self.tasks.iter().all(|entry| {
                text(&entry.key, 80)
                    && text(&entry.task, 20_000)
                    && queue_lists([&entry.to, &entry.exclude], &entry.after)
            })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueEdit {
    key: String,
    #[serde(default, deserialize_with = "present")]
    task: Option<String>,
    #[serde(default, deserialize_with = "present")]
    to: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    exclude: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present")]
    after: Option<Vec<String>>,
    #[serde(default, deserialize_with = "present", rename = "urgent")]
    _urgent: Option<bool>,
    #[serde(default, deserialize_with = "present", rename = "review")]
    _review: Option<bool>,
}

impl Checked for QueueEdit {
    fn check(&self) -> bool {
        text(&self.key, 80)
            && self.task.as_ref().is_none_or(|task| text(task, 20_000))
            && queue_lists([&self.to, &self.exclude], &self.after)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueMove {
    cards: Vec<u64>,
    #[serde(default, deserialize_with = "present")]
    position: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    before: Option<u64>,
}

impl Checked for QueueMove {
    fn check(&self) -> bool {
        items(&self.cards, 50)
            && self.cards.iter().all(|value| card(*value))
            && self.position.is_none_or(|at| (1..=999).contains(&at))
            && self.before.is_none_or(card)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueRemove {
    keys: Vec<String>,
}

impl Checked for QueueRemove {
    fn check(&self) -> bool {
        items(&self.keys, 50) && self.keys.iter().all(|key| text(key, 80))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SendKey {
    key: String,
    to: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QueueSend {
    tasks: Vec<SendKey>,
}

impl Checked for QueueSend {
    fn check(&self) -> bool {
        items(&self.tasks, 50)
            && self
                .tasks
                .iter()
                .all(|entry| text(&entry.key, 80) && text(&entry.to, 200))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleAdd {
    rule: String,
}

impl Checked for RuleAdd {
    fn check(&self) -> bool {
        text(&self.rule, 300)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RuleUpdate {
    rule: String,
    new_rule: String,
}

impl Checked for RuleUpdate {
    fn check(&self) -> bool {
        text(&self.rule, 300) && text(&self.new_rule, 300)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleRemove {
    rules: Vec<String>,
}

impl Checked for RuleRemove {
    fn check(&self) -> bool {
        items(&self.rules, 20) && self.rules.iter().all(|rule| text(rule, 300))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleRead {
    file: String,
}

impl Checked for RuleRead {
    fn check(&self) -> bool {
        text(&self.file, 200)
    }
}

const TOOLS: [&str; 17] = [
    "team_rule_add",
    "team_rule_update",
    "team_rule_remove",
    "team_rule_read",
    "team_send",
    "team_cancel",
    "team_task_return",
    "team_task_status",
    "team_queue_add",
    "team_queue_edit",
    "team_queue_move",
    "team_queue_remove",
    "team_queue_send",
    "t3_team_context",
    "t3_team_plan_tasks",
    "t3_team_workflow_design",
    "t3_team_workflow_apply",
];

/// The changes a queue tool asks for, read the way the team chat reads a call.
fn ops_of(tool: &'static str, arguments: &Map<String, Value>) -> Vec<QueueOp> {
    asked_ops(tool, &Value::Object(arguments.clone()), &Value::Null)
}

/// Decodes the parameters, checks the tool's access rule, and runs it, as `McpToolAccess` does.
async fn run_as<H, T>(
    host: &H,
    scope: &McpInvocationScope,
    access: Access<'_>,
    arguments: Map<String, Value>,
    handle: impl AsyncFnOnce(T) -> Answer,
) -> Answer
where
    H: TeamHost,
    T: DeserializeOwned + Checked,
{
    let input = decode::<T>(arguments)?;
    check_here(&access, scope, host).await?;
    handle(input).await
}

/// One call of one of the team's tools.
pub async fn run<H: TeamHost>(
    host: &H,
    scope: &McpInvocationScope,
    tool: &str,
    arguments: Map<String, Value>,
) -> ToolOutcome {
    use Access::{ActsAsCaller as Acts, ReadsAsCaller as Reads};
    let h = host;
    let a = arguments;
    let answer = match tool {
        "team_rule_add" => run_as(h, scope, Acts, a, async |i| rule_add(h, scope, i).await).await,
        "team_rule_update" => {
            run_as(h, scope, Acts, a, async |i| rule_update(h, scope, i).await).await
        }
        "team_rule_remove" => {
            run_as(h, scope, Acts, a, async |i| rule_remove(h, scope, i).await).await
        }
        "team_rule_read" => {
            run_as(h, scope, Reads, a, async |i| rule_read(h, scope, i).await).await
        }
        "team_send" => run_as(h, scope, Acts, a, async |i| send(h, scope, i).await).await,
        "team_cancel" => run_as(h, scope, Acts, a, async |i| cancel(h, scope, i).await).await,
        "team_task_return" => {
            run_as(h, scope, Acts, a, async |i| task_return(h, scope, i).await).await
        }
        "team_task_status" => {
            run_as(h, scope, Acts, a, async |i| task_status(h, scope, i).await).await
        }
        "team_queue_add" => {
            let ops = ops_of("team_queue_add", &a);
            run_as(h, scope, Acts, a, async |i| {
                queue_add(h, scope, i, &ops).await
            })
            .await
        }
        "team_queue_edit" => {
            let ops = ops_of("team_queue_edit", &a);
            run_as(h, scope, Acts, a, async |i| {
                queue_edit(h, scope, i, &ops).await
            })
            .await
        }
        "team_queue_move" => {
            let ops = ops_of("team_queue_move", &a);
            run_as(h, scope, Acts, a, async |i| {
                queue_move(h, scope, i, &ops).await
            })
            .await
        }
        "team_queue_remove" => {
            let ops = ops_of("team_queue_remove", &a);
            run_as(h, scope, Acts, a, async |i| {
                queue_remove(h, scope, i, &ops).await
            })
            .await
        }
        "team_queue_send" => {
            let send_keys = async |i: QueueSend| {
                let describe: Vec<String> = i
                    .tasks
                    .iter()
                    .map(|entry| format!("\"{}\" goes to {} next", entry.key, entry.to))
                    .collect();
                let entries: Vec<(&str, Option<&str>)> = i
                    .tasks
                    .iter()
                    .map(|entry| (entry.key.as_str(), Some(entry.to.as_str())))
                    .collect();
                let warnings = check_keys(h, scope, &entries).await?;
                let mut message = vec![format!(
                    "{} when your turn ends. {CARDS_WAIT}",
                    describe.join("; ")
                )];
                message.extend(warnings);
                Ok(json!({ "message": message.join(" ") }))
            };
            run_as(h, scope, Acts, a, send_keys).await
        }
        "t3_team_context" => run_as(h, scope, Reads, a, async |i| context(h, scope, i).await).await,
        "t3_team_plan_tasks" => {
            let planning = async |i: PlanArguments| plan(h, scope, Plan::from(i)).await;
            run_as(h, scope, Acts, a, planning).await
        }
        "t3_team_workflow_design" => {
            let designing = async |i: WorkflowArguments| design(h, scope, Workflow::from(i)).await;
            run_as(h, scope, Reads, a, designing).await
        }
        "t3_team_workflow_apply" => {
            let applying = async |i: WorkflowArguments| apply(h, scope, Workflow::from(i)).await;
            run_as(h, scope, Acts, a, applying).await
        }
        _ => Err(Stop::DeferredTool),
    };
    match answer {
        Ok(value) => ToolOutcome::Success(value),
        Err(Stop::Fail(failure)) => failure.into(),
        Err(Stop::DeferredTool) => ToolOutcome::DeferredTool,
    }
}

fn call_tool(tool: &'static str, call: ToolCall) -> BoxFuture<'static, ToolOutcome> {
    async move {
        let Some(host) = ServerTeamHost::of(&call.host) else {
            return ToolOutcome::DeferredTool;
        };
        run(&host, &call.scope, tool, call.arguments).await
    }
    .boxed()
}

pub fn handler(tool: &str) -> Option<ToolHandler> {
    macro_rules! tools {
        ($($index:literal)*) => {
            [$((|call| call_tool(TOOLS[$index], call)) as ToolHandler),*]
        };
    }
    let handlers = tools!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16);
    TOOLS
        .iter()
        .position(|name| *name == tool)
        .map(|index| handlers[index])
}

#[cfg(test)]
#[path = "handlers_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
