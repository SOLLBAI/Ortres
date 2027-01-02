//! Port of `apps/server/src/mcp/toolkits/worktree/handlers.ts`.

use std::sync::Arc;

use futures::FutureExt as _;
use ortres_store::thread_records::ProjectionRecordFilter;
use serde_json::{Map, Value, json};

use crate::mcp::mcp_invocation_context::{
    McpCapability, McpInvocationScope, OrchestratorMcpFailure,
};
use crate::mcp::mcp_tool_access::{Access, check_here};
use crate::mcp::thread_access::{ThreadAccessReads, read_thread, unavailable};
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};
use crate::mcp::worktree_mcp_service::{
    ListRefsError, WorktreeMcpError, WorktreeMcpFailure, WorktreeMcpHandoffInput,
    WorktreeMcpService, WorktreeProjects,
};
use ortres_shared::js_text::js_trim;

pub fn handler(tool: &str) -> Option<ToolHandler> {
    match tool {
        "t3_worktree_handoff" => Some(|call| answer(Tool::Handoff, call).boxed()),
        "t3_worktree_list" => Some(|call| answer(Tool::List, call).boxed()),
        "t3_worktree_status" => Some(|call| answer(Tool::Status, call).boxed()),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum Tool {
    Handoff,
    List,
    Status,
}

async fn answer(tool: Tool, call: ToolCall) -> ToolOutcome {
    let Some(running) = call.host.threads() else {
        return ToolOutcome::DeferredTool;
    };
    let tools = WorktreeTools {
        threads: running.runtime.threads.as_ref(),
        service: Arc::clone(&running.worktrees),
        projects: running.projects.clone(),
    };
    let (scope, arguments) = (&call.scope, &call.arguments);
    let result = match tool {
        Tool::Handoff => t3_worktree_handoff(&tools, scope, arguments).await,
        Tool::List => t3_worktree_list(&tools, scope, arguments).await,
        Tool::Status => t3_worktree_status(&tools, scope, arguments).await,
    };
    outcome(result)
}

fn outcome(result: Result<Value, WorktreeToolError>) -> ToolOutcome {
    let failure = match result {
        Ok(value) => return ToolOutcome::Success(value),
        Err(WorktreeToolError::DeferredTool) => return ToolOutcome::DeferredTool,
        Err(WorktreeToolError::Failure(failure)) => serde_json::to_value(failure),
        Err(WorktreeToolError::Refused(failure)) => serde_json::to_value(failure),
    };
    failure.map_or_else(
        |error| {
            tracing::error!(%error, "a worktree tool could not encode its failure");
            ToolOutcome::Defect
        },
        ToolOutcome::Failure,
    )
}

pub struct WorktreeTools<'a> {
    pub threads: &'a dyn ThreadAccessReads,
    pub service: Arc<WorktreeMcpService>,
    pub projects: Arc<dyn WorktreeProjects>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeToolError {
    Failure(WorktreeMcpFailure),
    Refused(OrchestratorMcpFailure),
    /// Only before the first write.
    DeferredTool,
}

impl From<WorktreeMcpFailure> for WorktreeToolError {
    fn from(failure: WorktreeMcpFailure) -> Self {
        Self::Failure(failure)
    }
}

impl From<OrchestratorMcpFailure> for WorktreeToolError {
    fn from(failure: OrchestratorMcpFailure) -> Self {
        Self::Refused(failure)
    }
}

impl From<WorktreeMcpError> for WorktreeToolError {
    fn from(error: WorktreeMcpError) -> Self {
        match error {
            WorktreeMcpError::Failure(failure) => Self::Failure(failure),
            WorktreeMcpError::DeferredTool => Self::DeferredTool,
        }
    }
}

fn encoded(result: impl serde::Serialize) -> Result<Value, WorktreeToolError> {
    // Plain data with text keys always encodes.
    serde_json::to_value(result).map_err(|_| unavailable().into())
}

const HANDOFF_ARGUMENTS: [&str; 5] = [
    "branch",
    "baseRef",
    "startFromOrigin",
    "runSetupScript",
    "continuationPrompt",
];
const LIST_ARGUMENTS: [&str; 7] = [
    "environmentId",
    "threadId",
    "query",
    "cursor",
    "limit",
    "refKind",
    "includeMatchingRemoteRefs",
];

/// A name the tool does not declare is Node's to refuse.
fn takes_only(arguments: &Map<String, Value>, declared: &[&str]) -> bool {
    arguments
        .keys()
        .all(|name| declared.contains(&name.as_str()))
}

/// `VcsListRefsInput.query`.
const QUERY_MAX_LENGTH: usize = 256;
/// `GIT_LIST_BRANCHES_MAX_LIMIT`.
const LIMIT_MAX: u64 = 200;

/// The thread a `t3_worktree_list` names and its `VcsListRefsInput` fields; `None` for what the
/// schema refuses.
fn decode_list(arguments: &Map<String, Value>) -> Option<(Option<String>, Map<String, Value>)> {
    let text = |value: &Value| {
        let text = js_trim(value.as_str()?);
        (!text.is_empty()).then(|| text.to_owned())
    };
    let thread_id = match arguments.get("threadId") {
        None => None,
        Some(value) => Some(text(value)?),
    };
    let mut refs = Map::new();
    if let Some(value) = arguments.get("query") {
        let query = text(value)?;
        if query.encode_utf16().count() > QUERY_MAX_LENGTH {
            return None;
        }
        refs.insert("query".to_owned(), json!(query));
    }
    for (key, range) in [("cursor", 0..=(1_u64 << 53) - 1), ("limit", 1..=LIMIT_MAX)] {
        if let Some(value) = arguments.get(key) {
            let number = value.as_u64().filter(|number| range.contains(number))?;
            refs.insert(key.to_owned(), json!(number));
        }
    }
    if let Some(value) = arguments.get("refKind") {
        let kind = value
            .as_str()
            .filter(|kind| matches!(*kind, "all" | "local" | "remote"))?;
        refs.insert("refKind".to_owned(), json!(kind));
    }
    if let Some(value) = arguments.get("includeMatchingRemoteRefs") {
        refs.insert(
            "includeMatchingRemoteRefs".to_owned(),
            json!(value.as_bool()?),
        );
    }
    Some((thread_id, refs))
}

pub async fn t3_worktree_list(
    tools: &WorktreeTools<'_>,
    scope: &McpInvocationScope,
    arguments: &Map<String, Value>,
) -> Result<Value, WorktreeToolError> {
    // `takeEnvironmentId`: a linked environment's list is Node's to forward.
    let here = arguments.get("environmentId").is_none_or(|id| {
        id.as_str()
            .is_some_and(|id| js_trim(id) == scope.environment_id)
    });
    let decoded = decode_list(arguments).filter(|_| here && takes_only(arguments, &LIST_ARGUMENTS));
    let Some((thread_id, refs)) = decoded else {
        return Err(WorktreeToolError::DeferredTool);
    };
    if !scope.capabilities.contains(&McpCapability::Worktree) {
        return Err(OrchestratorMcpFailure {
            code: "capability_denied",
            message: "This credential cannot inspect worktrees.".to_owned(),
        }
        .into());
    }
    let (_, records) = read_thread(
        scope,
        tools.threads,
        thread_id.as_deref(),
        &[],
        ProjectionRecordFilter::default(),
    )
    .await?;
    let thread = records.thread;
    let project_id = thread["projectId"].as_str().unwrap_or_default();
    let project = tools.projects.get_by_id(project_id).await;
    let Some(project) = project.map_err(|_| unavailable())? else {
        return Err(OrchestratorMcpFailure {
            code: "invalid_request",
            message: "The project was not found.".to_owned(),
        }
        .into());
    };
    let listed = tools
        .service
        .list_refs(
            thread["worktreePath"].as_str(),
            &project.workspace_root,
            refs,
        )
        .await;
    listed.map_err(|error| match error {
        ListRefsError::Failed(_) => unavailable().into(),
        ListRefsError::DeferredTool => WorktreeToolError::DeferredTool,
    })
}

pub async fn t3_worktree_handoff(
    tools: &WorktreeTools<'_>,
    scope: &McpInvocationScope,
    arguments: &Map<String, Value>,
) -> Result<Value, WorktreeToolError> {
    let input = WorktreeMcpHandoffInput::decode(arguments)
        .filter(|_| takes_only(arguments, &HANDOFF_ARGUMENTS));
    let Some(input) = input else {
        return Err(WorktreeToolError::DeferredTool);
    };
    check_here(&Access::ActsAsCaller, scope, tools.threads).await?;
    encoded(tools.service.handoff(scope, input).await?)
}

pub async fn t3_worktree_status(
    tools: &WorktreeTools<'_>,
    scope: &McpInvocationScope,
    arguments: &Map<String, Value>,
) -> Result<Value, WorktreeToolError> {
    if !takes_only(arguments, &[]) {
        return Err(WorktreeToolError::DeferredTool);
    }
    check_here(&Access::ReadsAsCaller, scope, tools.threads).await?;
    encoded(tools.service.status(scope).await?)
}

#[cfg(test)]
#[path = "handlers_tests.rs"]
mod tests;
