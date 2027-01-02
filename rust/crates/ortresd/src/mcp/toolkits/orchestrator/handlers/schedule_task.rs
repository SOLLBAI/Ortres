//! `schedule_task` of `apps/server/src/mcp/toolkits/orchestrator/handlers.ts`, with `scheduleTask`
//! and `updateScheduledTask` of `OrchestratorMcpService.ts`. It logs no argument: a webhook's
//! signature can hold a secret.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::thread_launch_service::ThreadLaunchWorkspaceStrategy;
use ortres_shared::js_text::js_trim;
use ortres_store::thread_records::ProjectionRecordField;
use ortres_store::thread_records::records::ThreadRecords;
use serde_json::{Map, Value, json};

use super::threads::{checked, decoded};
use crate::git_worktree_base_run::resolve_default_branch_name;
use crate::mcp::mcp_invocation_context::{ClientModes, McpInvocationScope};
use crate::mcp::mcp_tool_access::{Access, LinkedStart, RequestedModes};
use crate::mcp::orchestrator_mcp_service::{
    McpTarget, OrchestratorMcpError, OrchestratorMcpService, ResolveTarget, Result, failure,
    scheduled_task_summary, stable_command_id, target_argument,
};
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};
use crate::scheduled_tasks::host::{Hosted, SCHEDULED_TASKS};
use crate::scheduled_tasks::schedule::ScheduledTaskSchedule;
use crate::scheduled_tasks::scheduled_task_service::{
    ScheduledTask, ScheduledTaskUpsertInput, ThreadMode, UpsertSchedule, UpsertSignature,
    decode_upsert_schedule, parse_interaction_mode, parse_runtime_mode,
    scheduled_task_id_for_command, scheduled_task_thread_mode,
};
use crate::server_source_control_host::SourceControlHost;

const DECLARED: [&str; 10] = [
    "projectId",
    "prompt",
    "schedule",
    "target",
    "title",
    "enabled",
    "bindToCurrentThread",
    "freshSession",
    "clientRequestId",
    "scheduledTaskId",
];
const MAX_PROMPT: usize = 120_000;
const MAX_TITLE: usize = 512;
const MAX_CLIENT_REQUEST_ID: usize = 256;
const DERIVED_TITLE: usize = 80;

pub fn handler(tool: &str) -> Option<ToolHandler> {
    (tool == "schedule_task").then_some(|call| save(call).boxed())
}

/// `OrchestratorMcpSaveScheduledTaskInput`.
#[derive(Clone, Default)]
struct SaveInput {
    project_id: Option<String>,
    prompt: Option<String>,
    schedule: Option<UpsertSchedule>,
    target: Option<McpTarget>,
    title: Option<String>,
    enabled: Option<bool>,
    bind_to_current_thread: Option<bool>,
    fresh_session: Option<bool>,
    client_request_id: Option<String>,
    scheduled_task_id: Option<String>,
}

/// An absent key is `Some(None)`; `None` is Node's to refuse.
fn optional<T>(
    arguments: &Map<String, Value>,
    key: &str,
    read: impl FnOnce(&Value) -> Option<T>,
) -> Option<Option<T>> {
    match arguments.get(key) {
        None => Some(None),
        Some(value) => read(value).map(Some),
    }
}

/// `TrimmedNonEmptyString` of at most `max` UTF-16 units.
fn text(value: &Value, max: usize) -> Option<String> {
    let text = js_trim(value.as_str()?);
    (!text.is_empty() && text.encode_utf16().count() <= max).then(|| text.to_owned())
}

/// `OrchestratorMcpSchedule`: some agents send the object as JSON text.
fn schedule(value: &Value) -> Option<UpsertSchedule> {
    match value.as_str() {
        None => decode_upsert_schedule(value),
        Some(json) => decode_upsert_schedule(&serde_json::from_str(json).ok()?),
    }
}

impl SaveInput {
    fn decode(arguments: &Map<String, Value>) -> Option<Self> {
        let id = |key: &str| optional(arguments, key, |value| text(value, usize::MAX));
        let flag = |key: &str| optional(arguments, key, Value::as_bool);
        Some(Self {
            project_id: id("projectId")?,
            prompt: optional(arguments, "prompt", |value| text(value, MAX_PROMPT))?,
            schedule: optional(arguments, "schedule", schedule)?,
            target: optional(arguments, "target", target_argument)?,
            title: optional(arguments, "title", |value| text(value, MAX_TITLE))?,
            enabled: flag("enabled")?,
            bind_to_current_thread: flag("bindToCurrentThread")?,
            fresh_session: flag("freshSession")?,
            client_request_id: optional(arguments, "clientRequestId", |value| {
                text(value, MAX_CLIENT_REQUEST_ID)
            })?,
            scheduled_task_id: id("scheduledTaskId")?,
        })
    }
}

type Reply<'a, T> = BoxFuture<'a, std::result::Result<T, String>>;

/// The calls of `ScheduledTaskService` and Git this tool makes. Errors are the
/// `ScheduledTaskError`'s message.
trait Schedules: Send + Sync {
    fn list(&self) -> Reply<'_, Vec<ScheduledTask>>;

    fn upsert(&self, input: ScheduledTaskUpsertInput) -> Reply<'_, ScheduledTask>;

    /// `resolveScheduledTaskBaseRef`.
    fn base_ref<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, String>;
}

struct Live {
    hosted: Hosted,
    host: Arc<dyn SourceControlHost>,
    git: String,
}

impl Schedules for Live {
    fn list(&self) -> Reply<'_, Vec<ScheduledTask>> {
        async move {
            let listed = self.hosted.run(async move |service| service.list().await);
            let listed = listed.await.map_err(|failure| format!("{failure:?}"))?;
            Ok(listed.map_err(|error| error.message)?.tasks)
        }
        .boxed()
    }

    fn upsert(&self, input: ScheduledTaskUpsertInput) -> Reply<'_, ScheduledTask> {
        async move {
            let saved = self
                .hosted
                .run(async move |service| service.upsert(input).await);
            let saved = saved.await.map_err(|failure| format!("{failure:?}"))?;
            saved.map_err(|error| error.message)
        }
        .boxed()
    }

    fn base_ref<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, String> {
        async move {
            let remote = self.host.resolve_primary_remote_name(cwd.to_owned()).await;
            let remote = remote.ok();
            let default = match &remote {
                None => None,
                Some(remote) => resolve_default_branch_name(&self.git, cwd, remote)
                    .await
                    .ok()
                    .flatten(),
            };
            for (full, name) in base_ref_candidates(remote.as_deref(), default.as_deref()) {
                if self.host.resolve_commit(cwd.to_owned(), full).await.is_ok() {
                    return name;
                }
            }
            "main".to_owned()
        }
        .boxed()
    }
}

/// The full refs to try, each with the name a launch resolves it by. A launch resolves a bare name
/// through a local branch's upstream, or else assumes `origin`, so a remote's branch keeps its
/// remote. Fetch does not update a recorded HEAD, so the default can name a branch that is gone.
fn base_ref_candidates(remote: Option<&str>, default: Option<&str>) -> Vec<(String, String)> {
    const CONVENTIONAL: [&str; 2] = ["main", "master"];
    let remote_refs = remote.into_iter().flat_map(|remote| {
        default.into_iter().chain(CONVENTIONAL).map(move |branch| {
            (
                format!("refs/remotes/{remote}/{branch}"),
                format!("{remote}/{branch}"),
            )
        })
    });
    let local_refs = CONVENTIONAL.map(|branch| (format!("refs/heads/{branch}"), branch.to_owned()));
    remote_refs.chain(local_refs).collect()
}

async fn save(call: ToolCall) -> ToolOutcome {
    let (Some(call), Some(hosted), Some(running)) = (
        decoded(&call, "schedule_task", &DECLARED, SaveInput::decode),
        SCHEDULED_TASKS.get(),
        call.host.threads(),
    ) else {
        return ToolOutcome::DeferredTool;
    };
    let live = Live {
        hosted,
        host: Arc::clone(&running.source_control().host),
        git: running.tools.git.clone(),
    };
    let (service, scope, input) = (&call.service, &call.scope, call.input.clone());
    match input.scheduled_task_id.clone() {
        None => {
            // A scheduled run starts long after its caller, with nothing to carry the link.
            let access = Access::StartsThreads {
                requested: RequestedModes::default(),
                linked: LinkedStart::Refused("schedule tasks in this environment"),
            };
            checked(&call, access, create(service, &live, scope, input)).await
        }
        Some(id) => {
            let access = Access::Writes {
                linked_callers_allowed: false,
            };
            checked(&call, access, update(service, &live, scope, &id, input)).await
        }
    }
}

fn invalid_request(message: &str) -> OrchestratorMcpError {
    failure("invalid_request", message)
}

fn orchestration_failure(what: &'static str) -> impl FnOnce(String) -> OrchestratorMcpError {
    move |message| failure("orchestration_error", format!("{what}: {message}"))
}

fn encoded(task: &ScheduledTask) -> Result<Value> {
    serde_json::to_value(task).map_err(|error| OrchestratorMcpError::Defect(error.to_string()))
}

/// Why `bindToCurrentThread` cannot bind a task of `project_id`.
fn require_bindable(parent: Option<&ThreadRecords>, project_id: &str) -> Result<()> {
    match parent {
        None => Err(invalid_request(
            "bindToCurrentThread needs an agent running inside an Ortres thread.",
        )),
        Some(parent) if parent.thread["projectId"] != project_id => Err(invalid_request(
            "bindToCurrentThread binds to this thread, which belongs to a different project.",
        )),
        Some(_) => Ok(()),
    }
}

/// `scheduledTaskWorkspaceStrategy`.
async fn workspace_strategy(
    service: &OrchestratorMcpService,
    schedules: &dyn Schedules,
    bound_to_thread: bool,
    project_id: &str,
) -> Result<ThreadLaunchWorkspaceStrategy> {
    if bound_to_thread {
        return Ok(ThreadLaunchWorkspaceStrategy::Root { branch: None });
    }
    let project = service.require_project(project_id).await?;
    Ok(ThreadLaunchWorkspaceStrategy::Worktree {
        base_ref: schedules.base_ref(&project.workspace_root).await,
        branch: None,
        start_from_origin: Some(true),
        repositories: None,
    })
}

/// The first line of a trimmed prompt, never cut inside a character.
fn derived_title(prompt: &str) -> String {
    let line = js_trim(prompt.split('\n').next().unwrap_or_default());
    let mut units = 0;
    line.chars()
        .take_while(|next| {
            units += next.len_utf16();
            units <= DERIVED_TITLE
        })
        .collect()
}

fn owned_thread_id(parent: Option<&ThreadRecords>) -> Option<String> {
    parent?.thread["id"].as_str().map(str::to_owned)
}

async fn resolve_model_selection(
    service: &OrchestratorMcpService,
    parent_thread: &Value,
    cwd: Option<String>,
    target: Option<&McpTarget>,
    is_retry: bool,
) -> Result<Value> {
    let providers = service.providers.get_providers().await;
    let resolved = service
        .resolve_target_rechecking(
            ResolveTarget {
                parent_thread,
                project_id: None,
                target,
                providers: &providers,
                skip_project_enablement_filter: is_retry,
                skip_advertised_model_check: is_retry,
            },
            cwd.as_deref(),
            true,
        )
        .await?;
    Ok(resolved.model_selection)
}

/// `scheduleTask`.
async fn create(
    service: &OrchestratorMcpService,
    schedules: &dyn Schedules,
    scope: &McpInvocationScope,
    input: SaveInput,
) -> Result<Value> {
    let (Some(prompt), Some(schedule)) = (input.prompt, input.schedule) else {
        return Err(invalid_request(
            "A new scheduled task needs `prompt` and `schedule`.",
        ));
    };
    // The session is part of the key, so two callers with the same clientRequestId cannot collide
    // on one task row.
    let command_id = input
        .client_request_id
        .as_deref()
        .map(|key| stable_command_id(scope, key, "schedule-task", None));
    let is_retry = match &command_id {
        Some(id) => service.threads.has_receipt(id).await,
        None => false,
    };
    let caller = service
        .load_caller(scope, &[ProjectionRecordField::Runs])
        .await?;
    let (parent, limits) = (caller.parent.as_ref(), caller.limits);
    let project_id =
        OrchestratorMcpService::resolve_project_target(parent, input.project_id.as_deref(), None)?;
    service
        .assert_live_caller_for_other_project(scope, parent, &project_id)
        .await?;
    let project = service.require_project(&project_id).await?;
    let bind = input
        .bind_to_current_thread
        .unwrap_or_else(|| require_bindable(parent, &project_id).is_ok());
    if bind {
        require_bindable(parent, &project_id)?;
    }
    let inherited = match parent.map(|parent| &parent.thread["modelSelection"]) {
        Some(selection) if !selection.is_null() => selection.clone(),
        _ => service.project_default_model_selection(&project).await?,
    };
    let parent_thread = match parent {
        Some(parent) => {
            let mut thread = parent.thread.clone();
            thread["projectId"] = json!(project_id);
            if thread["modelSelection"].is_null() {
                thread["modelSelection"] = inherited.clone();
            }
            thread
        }
        None => json!({
            "projectId": project_id,
            "modelSelection": inherited,
        }),
    };
    let cwd = match parent {
        Some(parent) => service.parent_workspace_cwd(parent).await,
        None => Some(project.workspace_root.clone()),
    };
    let model_selection = resolve_model_selection(
        service,
        &parent_thread,
        cwd,
        input.target.as_ref(),
        is_retry,
    )
    .await?;
    let modes = (
        parse_runtime_mode(limits.runtime_mode.as_str()),
        parse_interaction_mode(limits.interaction_mode.as_str()),
    );
    let (Some(runtime_mode), Some(interaction_mode)) = modes else {
        return Err(OrchestratorMcpError::Defect(
            "The caller has modes the scheduler cannot read.".to_owned(),
        ));
    };
    let upsert = ScheduledTaskUpsertInput {
        id: None,
        require_existing: false,
        command_id: command_id.clone(),
        title: input.title.unwrap_or_else(|| derived_title(&prompt)),
        prompt,
        enabled: input.enabled.unwrap_or(true),
        schedule,
        thread_id: if bind { owned_thread_id(parent) } else { None },
        unbind_thread: false,
        thread_mode: Some(if input.fresh_session == Some(true) {
            ThreadMode::FreshSession
        } else if bind {
            ThreadMode::Continue
        } else {
            ThreadMode::NewThread
        }),
        workspace_strategy: workspace_strategy(service, schedules, bind, &project_id).await?,
        project_id,
        model_selection,
        runtime_mode,
        interaction_mode,
        created_by: Some("agent".to_owned()),
        creation_source: Some("mcp".to_owned()),
    };
    // A replayed key rewrites the task it created, which its user may since have raised or
    // rebound: that is an edit of the task as it now stands.
    if let Some(command_id) = &command_id {
        let replayed_id = scheduled_task_id_for_command(command_id);
        let tasks = schedules.list().await;
        let tasks = tasks.map_err(orchestration_failure("Could not load scheduled task"))?;
        if let Some(replayed) = tasks.iter().find(|task| task.id == replayed_id) {
            service
                .require_scheduled_task_within_limits(&encoded(replayed)?, limits)
                .await?;
        }
    }
    let task = schedules.upsert(upsert).await;
    let task = task.map_err(orchestration_failure("Could not schedule task"))?;
    summarize(service, scope, parent, limits, &task).await
}

/// `summarizeScheduledTask`: a webhook's URL goes only to a caller allowed to start its runs. That
/// is never a read-only client, and a thread only with a live turn at modes covering the task's.
async fn summarize(
    service: &OrchestratorMcpService,
    scope: &McpInvocationScope,
    parent: Option<&ThreadRecords>,
    limits: ClientModes,
    task: &ScheduledTask,
) -> Result<Value> {
    let encoded = encoded(task)?;
    let mut summary = scheduled_task_summary(&encoded);
    let url = task
        .webhook
        .as_ref()
        .and_then(|webhook| webhook.url.as_ref());
    let Some(url) = url.filter(|_| task.blocked_by_policy.is_none()) else {
        return Ok(summary);
    };
    // The access rule already refused a read-only client.
    let live = match parent {
        None => true,
        Some(parent) => service.assert_live_caller(scope, parent).await.is_ok(),
    };
    let may_run = live
        && service
            .require_scheduled_task_within_limits(&encoded, limits)
            .await
            .is_ok();
    if may_run && let Some(summary) = summary.as_object_mut() {
        // The place the schema gives it.
        let signature = summary.shift_remove("webhookSignature");
        summary.insert("webhookUrl".to_owned(), json!(url));
        summary.extend(signature.map(|signature| ("webhookSignature".to_owned(), signature)));
    }
    Ok(summary)
}

/// A stored schedule as a save takes it; without a secret, the stored one stays.
fn kept_schedule(schedule: &ScheduledTaskSchedule) -> UpsertSchedule {
    match schedule {
        ScheduledTaskSchedule::Webhook {
            signature,
            max_delivery_age_minutes,
            dedupe,
            filters,
        } => UpsertSchedule::Webhook {
            signature: signature.clone().map(|signature| UpsertSignature {
                signature,
                secret: None,
                secret_ref: None,
            }),
            max_delivery_age_minutes: max_delivery_age_minutes.flatten(),
            dedupe: dedupe.clone(),
            filters: filters.clone(),
        },
        timed => UpsertSchedule::Timed(timed.clone()),
    }
}

fn updated_thread_mode(input: &SaveInput, existing: &ScheduledTask, bound: bool) -> ThreadMode {
    let stored = scheduled_task_thread_mode(existing);
    let (fresh, bind) = (input.fresh_session, input.bind_to_current_thread);
    if fresh.is_none() && bind.is_none() {
        return stored;
    }
    let keeps_fresh = bind != Some(false) && stored == ThreadMode::FreshSession;
    if fresh.unwrap_or(keeps_fresh) {
        ThreadMode::FreshSession
    } else if !bound && (bind == Some(false) || stored == ThreadMode::NewThread) {
        ThreadMode::NewThread
    } else {
        ThreadMode::Continue
    }
}

/// `updateScheduledTask`.
async fn update(
    service: &OrchestratorMcpService,
    schedules: &dyn Schedules,
    scope: &McpInvocationScope,
    task_id: &str,
    input: SaveInput,
) -> Result<Value> {
    let caller = service
        .load_caller(scope, &[ProjectionRecordField::Runs])
        .await?;
    let parent = caller.parent.as_ref();
    // `loadScheduledTask`.
    let tasks = schedules.list().await;
    let tasks = tasks.map_err(orchestration_failure("Could not load scheduled task"))?;
    let Some(existing) = tasks.into_iter().find(|task| task.id == task_id) else {
        return Err(failure(
            "task_not_found",
            format!("Scheduled task {task_id} was not found."),
        ));
    };
    service
        .require_scheduled_task_within_limits(&encoded(&existing)?, caller.limits)
        .await?;
    service
        .assert_live_caller_for_other_project(scope, parent, &existing.project_id)
        .await?;
    let bind = input.bind_to_current_thread;
    if bind == Some(true) {
        require_bindable(parent, &existing.project_id)?;
    }
    // A save keeps a bound thread unless the task goes back to new threads, so this pair would
    // leave runs in the old thread.
    if bind == Some(false) && input.fresh_session == Some(true) && existing.thread_id.is_some() {
        return Err(invalid_request(
            "To move this task to a new thread with fresh sessions, first unbind it with bindToCurrentThread: false, then set freshSession: true in a second call.",
        ));
    }
    let thread_id = match bind {
        None => existing.thread_id.clone(),
        Some(true) => owned_thread_id(parent),
        Some(false) => None,
    };
    let bound = thread_id.is_some();
    // Reset only when the binding flips, so unbinding cannot leave runs in the shared checkout.
    let workspace_strategy = if bound == existing.thread_id.is_some() {
        existing.workspace_strategy.clone()
    } else {
        workspace_strategy(service, schedules, bound, &existing.project_id).await?
    };
    let model_selection = match input.target.as_ref() {
        None => existing.model_selection.clone(),
        Some(target) => {
            let inherited = if existing.model_selection.is_null() {
                let project = service.require_project(&existing.project_id).await?;
                service.project_default_model_selection(&project).await?
            } else {
                existing.model_selection.clone()
            };
            let parent_thread = json!({
                "projectId": existing.project_id,
                "modelSelection": inherited,
            });
            let cwd = match parent {
                Some(parent) => service.parent_workspace_cwd(parent).await,
                None => service
                    .require_project(&existing.project_id)
                    .await
                    .ok()
                    .map(|project| project.workspace_root),
            };
            resolve_model_selection(service, &parent_thread, cwd, Some(target), false).await?
        }
    };
    let upsert = ScheduledTaskUpsertInput {
        thread_mode: Some(updated_thread_mode(&input, &existing, bound)),
        id: Some(existing.id),
        require_existing: true,
        command_id: None,
        title: input.title.unwrap_or(existing.title),
        prompt: input.prompt.unwrap_or(existing.prompt),
        enabled: input.enabled.unwrap_or(existing.enabled),
        schedule: input
            .schedule
            .unwrap_or_else(|| kept_schedule(&existing.schedule)),
        project_id: existing.project_id,
        thread_id,
        unbind_thread: false,
        workspace_strategy,
        model_selection,
        runtime_mode: existing.runtime_mode,
        interaction_mode: existing.interaction_mode,
        created_by: Some(existing.created_by),
        creation_source: Some(existing.creation_source),
    };
    let task = schedules.upsert(upsert).await;
    let task = task.map_err(orchestration_failure("Could not update scheduled task"))?;
    Ok(scheduled_task_summary(&encoded(&task)?))
}

#[cfg(test)]
#[path = "schedule_task_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
