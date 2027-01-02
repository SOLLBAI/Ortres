#![allow(dead_code)]

//! Port of `apps/server/src/workflows/WorkflowAgentThreads.ts`: agent steps as threads. A step's
//! turn is an ordinary thread turn that was asked for a result.

use std::time::Duration;

use futures::future::{BoxFuture, FutureExt};
use ortres_orchestration::dispatch_mode_limit::{ProviderInteractionMode, RuntimeMode};
use ortres_orchestration::orchestrator::{OrchestratorV2, subagent_result_for_run};
use ortres_orchestration::run_execution_service::RunExecutionServerSettings;
use ortres_orchestration::sql_client::Clock;
use ortres_orchestration::thread_issue_service::{
    LinkThreadIssueInput, LinkedIssueThreads, ThreadIssueKey, ThreadIssueLinkSource,
    ThreadIssueOrchestrator, ThreadIssueService,
};
use ortres_orchestration::thread_launch_service::{
    LaunchProviders, ThreadLaunchInitialMessage, ThreadLaunchInput, ThreadLaunchResult,
    ThreadLaunchService, ThreadLaunchWorkspaceStrategy,
};
use ortres_orchestration::thread_management_service::{
    ThreadManagementInterruptInput, ThreadManagementInterruptResult, ThreadManagementSendInput,
    ThreadManagementSendMode, ThreadManagementService, ThreadManagementWaitInput,
    ThreadManagementWaitResult,
};
use ortres_shared::project_settings::{
    LegacyProjectSettingsFields, ThreadEnvMode, resolve_project_settings,
};
use ortres_shared::usage_limits::{NewThreadModelInput, resolve_new_thread_model_selection};
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::run_references::{StepReferences, note_reference};
use super::workflow_agent_links::{PeerCalls, StartInput, WorkflowAgentLinks};
use super::workflow_agents::{
    AgentLaunch, AgentModel, AgentResult, AgentTurn, WorkflowAgentError, WorkflowAgents,
    is_project_path, launchOnContinue,
};
use super::workflow_forge::{IssueAddress, WorkflowForge, linked_pull_request_references};
use crate::peer::peer_mcp_client::PeerMcpClient;
use crate::project::project_service::ProjectService;
use crate::source_control::thread_pull_requests::ThreadPullRequests;

// A turn can run for hours. Each look is bounded so a wait that lost its event is asked again.
const WAIT_SLICE: Duration = Duration::from_secs(10 * 60);

fn failed<E: std::fmt::Display>(reason: &str) -> impl FnOnce(E) -> WorkflowAgentError {
    move |cause| WorkflowAgentError {
        reason: format!("{reason}: {cause}"),
    }
}

fn error(reason: impl Into<String>) -> WorkflowAgentError {
    WorkflowAgentError {
        reason: reason.into(),
    }
}

/// Whether the run's latest error item says the provider's usage limit was reached, and when it
/// resets.
fn usage_limit_failure(
    turn_items: &[Value],
    run_id: &str,
) -> Option<(Option<bool>, Option<String>)> {
    let latest = turn_items.iter().rev().find(|item| {
        item["runId"].as_str() == Some(run_id) && item["type"].as_str() == Some("error")
    })?;
    let failure = latest.get("failure")?;
    if failure["class"].as_str() != Some("usage_limit") {
        return None;
    }
    let reset_at = failure["resetAt"].as_str().map(str::to_owned);
    Some((Some(true), reset_at))
}

/// The calls of `ThreadManagementService` an agent step makes. Errors are the cause's message.
pub trait AgentThreads: Send + Sync {
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, String>>;
    /// The id of the run that took the message.
    fn send_to_thread<'a>(
        &'a self,
        input: &'a ThreadManagementSendInput,
    ) -> BoxFuture<'a, Result<String, String>>;
    fn wait_for_thread<'a>(
        &'a self,
        input: &'a ThreadManagementWaitInput,
    ) -> BoxFuture<'a, Result<ThreadManagementWaitResult, String>>;
    /// Whether an interrupt was requested: there was a turn to stop.
    fn interrupt_thread<'a>(
        &'a self,
        input: &'a ThreadManagementInterruptInput,
    ) -> BoxFuture<'a, Result<bool, String>>;
    /// The thread's messages, turn items and provider turns.
    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<ThreadRecords, String>>;
}

impl AgentThreads for ThreadManagementService<OrchestratorV2> {
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, String>> {
        async move {
            let shell = (**self).get_thread_shell(thread_id).await;
            shell.map_err(|cause| cause.to_string())
        }
        .boxed()
    }

    fn send_to_thread<'a>(
        &'a self,
        input: &'a ThreadManagementSendInput,
    ) -> BoxFuture<'a, Result<String, String>> {
        async move {
            let sent = (**self).send_to_thread(input).await;
            let sent = sent.map_err(|cause| cause.to_string())?;
            Ok(sent.run["id"].as_str().unwrap_or_default().to_owned())
        }
        .boxed()
    }

    fn wait_for_thread<'a>(
        &'a self,
        input: &'a ThreadManagementWaitInput,
    ) -> BoxFuture<'a, Result<ThreadManagementWaitResult, String>> {
        async move {
            let waited = (**self).wait_for_thread(input).await;
            waited.map_err(|cause| cause.to_string())
        }
        .boxed()
    }

    fn interrupt_thread<'a>(
        &'a self,
        input: &'a ThreadManagementInterruptInput,
    ) -> BoxFuture<'a, Result<bool, String>> {
        async move {
            let stopped = (**self).interrupt_thread(input).await;
            let stopped = stopped.map_err(|cause| cause.to_string())?;
            Ok(matches!(
                stopped,
                ThreadManagementInterruptResult::InterruptRequested { .. }
            ))
        }
        .boxed()
    }

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<ThreadRecords, String>> {
        async move {
            let fields = [
                ProjectionRecordField::Messages,
                ProjectionRecordField::TurnItems,
                ProjectionRecordField::ProviderTurns,
            ];
            let records = (**self)
                .get_thread_records(thread_id, &fields, ProjectionRecordFilter::default())
                .await;
            records.map_err(|cause| cause.to_string())
        }
        .boxed()
    }
}

/// `ThreadLaunchService.launch`.
pub trait AgentLaunches: Send + Sync {
    fn launch(&self, input: ThreadLaunchInput)
    -> BoxFuture<'_, Result<ThreadLaunchResult, String>>;
}

impl AgentLaunches for ThreadLaunchService {
    fn launch(
        &self,
        input: ThreadLaunchInput,
    ) -> BoxFuture<'_, Result<ThreadLaunchResult, String>> {
        async move {
            let launched = ThreadLaunchService::launch(self, input).await;
            launched.map_err(|cause| cause.to_string())
        }
        .boxed()
    }
}

/// What a step reads of `ProjectService`.
pub trait AgentProjects: Send + Sync {
    /// `getById`: the project's fields that settings still read.
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<LegacyProjectSettingsFields>, String>>;
    /// `getByWorkspaceRoot`: the project's id.
    fn get_by_workspace_root<'a>(
        &'a self,
        workspace_root: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, String>>;
}

impl AgentProjects for ProjectService {
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<LegacyProjectSettingsFields>, String>> {
        async move {
            let project = ProjectService::get_by_id(self, project_id, false).await;
            let project = project.map_err(|cause| cause.to_string())?;
            Ok(project.map(|project| LegacyProjectSettingsFields {
                default_model_selection: (project.default_model_selection)
                    .and_then(|selection| serde_json::from_value(selection).ok()),
                default_thread_env_mode: match project.default_thread_env_mode.as_deref() {
                    Some("local") => Some(ThreadEnvMode::Local),
                    Some("worktree") => Some(ThreadEnvMode::Worktree),
                    _ => None,
                },
            }))
        }
        .boxed()
    }

    fn get_by_workspace_root<'a>(
        &'a self,
        workspace_root: &'a str,
    ) -> BoxFuture<'a, Result<Option<String>, String>> {
        async move {
            let project = ProjectService::get_by_workspace_root(self, workspace_root, false).await;
            let project = project.map_err(|cause| cause.to_string())?;
            Ok(project.map(|project| project.id))
        }
        .boxed()
    }
}

/// `ThreadIssueService.link`.
pub trait AgentIssueLinks: Send + Sync {
    fn link<'a>(&'a self, input: &'a LinkThreadIssueInput) -> BoxFuture<'a, Result<(), String>>;
}

impl<O, L> AgentIssueLinks for ThreadIssueService<O, L>
where
    O: ThreadIssueOrchestrator + Send + Sync,
    O::Error: std::fmt::Display,
    L: LinkedIssueThreads + Send + Sync,
{
    fn link<'a>(&'a self, input: &'a LinkThreadIssueInput) -> BoxFuture<'a, Result<(), String>> {
        async move {
            let linked = ThreadIssueService::link(self, input).await;
            linked.map(|_| ()).map_err(|cause| cause.to_string())
        }
        .boxed()
    }
}

/// What `make` closes over.
pub struct WorkflowAgentThreadsServices<P = PeerMcpClient> {
    pub threads: std::sync::Arc<dyn AgentThreads>,
    pub launches: std::sync::Arc<dyn AgentLaunches>,
    pub projects: std::sync::Arc<dyn AgentProjects>,
    pub providers: std::sync::Arc<dyn LaunchProviders>,
    pub settings: std::sync::Arc<dyn RunExecutionServerSettings>,
    pub links: WorkflowAgentLinks<P>,
    pub forge: WorkflowForge,
    /// Which pull request links a thread holds.
    pub hosts: ThreadPullRequests,
    pub thread_issues: std::sync::Arc<dyn AgentIssueLinks>,
    /// `ServerEnvironment.getEnvironmentId`.
    pub here: String,
    pub clock: Clock,
}

pub struct WorkflowAgentThreads<P = PeerMcpClient>(WorkflowAgentThreadsServices<P>);

/// `make` and `layer`.
pub fn make<P: PeerCalls>(services: WorkflowAgentThreadsServices<P>) -> WorkflowAgentThreads<P> {
    WorkflowAgentThreads(services)
}

/// Thread, message and command ids all derive from the step's key, so a start that is asked for
/// again after a crash finds the turn it already started.
fn id_of(key: &str) -> String {
    format!("workflow:{}", hex::encode(Sha256::digest(key.as_bytes())))
}

fn runtime_mode(mode: &str) -> Option<RuntimeMode> {
    [
        RuntimeMode::ApprovalRequired,
        RuntimeMode::AutoAcceptEdits,
        RuntimeMode::Auto,
        RuntimeMode::FullAccess,
    ]
    .into_iter()
    .find(|candidate| candidate.as_str() == mode)
}

fn interaction_mode(mode: &str) -> Option<ProviderInteractionMode> {
    [
        ProviderInteractionMode::Plan,
        ProviderInteractionMode::Default,
    ]
    .into_iter()
    .find(|candidate| candidate.as_str() == mode)
}

fn wait_input(
    project_id: &str,
    thread_id: &str,
    run_id: Option<&str>,
    timeout: Duration,
    until_output: bool,
) -> ThreadManagementWaitInput {
    ThreadManagementWaitInput {
        project_id: project_id.to_owned(),
        thread_id: thread_id.to_owned(),
        run_id: run_id.map(str::to_owned),
        timeout_ms: u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
        until_delegated_work_settled: false,
        until_output,
        until_input: false,
    }
}

/// A turn that completed without the result it was asked for.
fn owes(run: &Value) -> bool {
    run["status"] == "completed" && run.get("outputSchema").is_some() && run.get("output").is_none()
}

/// What `start` reads of its input.
struct Start<'a> {
    key: &'a str,
    run_id: &'a str,
    workflow: &'a str,
    step: &'a str,
    title: &'a str,
    prompt: &'a str,
    output_schema: Option<&'a Value>,
    model: Option<&'a AgentModel>,
    project: Option<&'a str>,
    environment: Option<&'a str>,
    thread: Option<&'a str>,
    issue: Option<&'a Value>,
    launch: Option<&'a AgentLaunch>,
}

impl<P: PeerCalls + Send + Sync + 'static> WorkflowAgentThreads<P> {
    /// The linked environment a step names, or nothing when it names this one.
    fn elsewhere<'a>(&self, environment: Option<&'a str>) -> Option<&'a str> {
        environment.filter(|environment| *environment != self.0.here)
    }

    /// A tracker that is down must not cost the step its agent.
    async fn show_issue(&self, issue: Option<&Value>, thread_id: &str) {
        let Some(issue) = issue else {
            return;
        };
        let linked = async {
            let issue: IssueAddress =
                serde_json::from_value(issue.clone()).map_err(|cause| cause.to_string())?;
            let detail = self.0.forge.issues_read(&issue).await;
            let detail = detail.map_err(|cause| cause.reason)?;
            let tracker =
                serde_json::to_value(detail.tracker).map_err(|cause| cause.to_string())?;
            let summary = &detail.issue.summary;
            self.0
                .thread_issues
                .link(&LinkThreadIssueInput {
                    thread_id: thread_id.to_owned(),
                    project_id: detail.project_id.clone(),
                    issue: ThreadIssueKey {
                        tracker: tracker.as_str().unwrap_or_default().to_owned(),
                        host: detail.host.clone(),
                        scope: detail.scope.clone(),
                        key: summary.key.clone(),
                    },
                    url: summary.url.clone(),
                    display_key: summary.display_key.clone(),
                    title: summary.title.clone(),
                    source: ThreadIssueLinkSource::Agent,
                })
                .await
        };
        if let Err(reason) = linked.await {
            eprintln!(
                "Could not link a workflow agent's thread to its issue threadId={thread_id} reason={reason}"
            );
        }
    }

    /// What the agent opened or linked while it worked is part of what its step touched.
    async fn note_linked(
        &self,
        thread_id: &str,
        since_millis: Option<i64>,
        references: Option<&StepReferences>,
    ) {
        let Ok(Some(shell)) = self.0.threads.get_thread_shell(thread_id).await else {
            return;
        };
        for reference in linked_pull_request_references(&self.0.hosts, &shell, since_millis) {
            note_reference(references, reference).await;
        }
    }

    async fn project_defaults(
        &self,
        project_id: &str,
    ) -> Result<serde_json::Map<String, Value>, WorkflowAgentError> {
        let project = self.0.projects.get_by_id(project_id).await;
        let Some(project) = project.map_err(failed("Could not read the project"))? else {
            return Err(error(format!("Project {project_id} was not found.")));
        };
        let current = self.0.settings.get_settings().await;
        let current = current.map_err(failed("Could not read settings"))?;
        Ok(resolve_project_settings(&current, Some(project_id), Some(&project), None).settings)
    }

    async fn project_id_of(&self, project: &str) -> Result<String, WorkflowAgentError> {
        if !is_project_path(project) {
            return Ok(project.to_owned());
        }
        let found = self.0.projects.get_by_workspace_root(project).await;
        (found.map_err(failed("Could not read the project"))?)
            .ok_or_else(|| error(format!("No project is registered at {project}.")))
    }

    async fn start_step(&self, input: Start<'_>) -> Result<AgentTurn, WorkflowAgentError> {
        let id = id_of(input.key);
        let turn = |thread_id: &str, turn_id: &str| AgentTurn {
            thread_id: thread_id.to_owned(),
            turn_id: turn_id.to_owned(),
            environment: None,
            started_at: None,
            failed: None,
        };
        if let Some(environment) = self.elsewhere(input.environment) {
            let started = StartInput {
                run_id: input.run_id,
                workflow: input.workflow,
                step: input.step,
                title: input.title,
                prompt: input.prompt,
                output_schema: input.output_schema,
                model: input.model,
                project: input.project,
                thread: input.thread,
                launch: input.launch,
            };
            return self
                .0
                .links
                .start(started, environment, &id, &self.0.here)
                .await;
        }

        if let Some(thread) = input.thread {
            if input.launch.is_some() {
                return Err(launchOnContinue.clone());
            }
            let shell = self.0.threads.get_thread_shell(thread).await;
            let shell = shell.map_err(failed("Could not read the thread to continue"))?;
            let Some(shell) = shell.filter(|shell| shell["deletedAt"].is_null()) else {
                return Err(error(format!(
                    "Thread {thread} no longer exists, so it cannot be continued."
                )));
            };
            let sent = self
                .0
                .threads
                .send_to_thread(&ThreadManagementSendInput {
                    project_id: shell["projectId"].as_str().unwrap_or_default().to_owned(),
                    command_id: id.clone(),
                    thread_id: thread.to_owned(),
                    message_id: id,
                    scheduled_task_id: None,
                    sender_thread_id: None,
                    linked_sender: None,
                    text: input.prompt.to_owned(),
                    attachments: Vec::new(),
                    model_selection: None,
                    mode: ThreadManagementSendMode::Queue,
                    fresh_context: false,
                    output_schema: input.output_schema.cloned(),
                    created_by: "system".to_owned(),
                    creation_source: "server".to_owned(),
                })
                .await
                .map_err(failed("Could not send to the thread"))?;
            self.show_issue(input.issue, thread).await;
            return Ok(turn(thread, &sent));
        }

        let Some(project) = input.project else {
            return Err(error(
                "An agent step needs a `project` to start in, or a `thread` to continue.",
            ));
        };
        let project_id = self.project_id_of(project).await?;
        let defaults = self.project_defaults(&project_id).await?;
        let setting = |key: &str| defaults.get(key).filter(|value| !value.is_null());
        let model_selection = match input.model {
            Some(model) => {
                let mut selection = json!({
                    "instanceId": model.instance_id,
                    "model": model.model,
                });
                if let Some(options) = &model.options {
                    selection["options"] = Value::Array(options.clone());
                }
                Some(selection)
            }
            None => {
                let providers = self.0.providers.get_providers().await;
                resolve_new_thread_model_selection(NewThreadModelInput {
                    default_selection: setting("defaultModelSelection"),
                    explicit_selection: None,
                    fallback_selection: setting("fallbackModelSelection"),
                    providers: &providers,
                    now: (self.0.clock)(),
                    settings: Some(&defaults),
                    project_id: Some(&project_id),
                })
                .selection
                .cloned()
            }
        };
        let Some(model_selection) = model_selection else {
            return Err(error(format!(
                "Project {project} has no default model. Give the agent step a `model`."
            )));
        };
        let launch = input.launch;
        let workspace = match launch.and_then(|launch| launch.workspace.as_ref()) {
            Some(workspace) => serde_json::from_value(workspace.clone())
                .map_err(failed("Could not start the thread"))?,
            None => ThreadLaunchWorkspaceStrategy::Root { branch: None },
        };
        let runtime = (launch.and_then(|launch| launch.runtime_mode.as_deref()))
            .or_else(|| setting("defaultRuntimeMode").and_then(Value::as_str));
        let interaction = launch
            .and_then(|launch| launch.interaction_mode.as_deref())
            .unwrap_or("default");
        let launched = self
            .0
            .launches
            .launch(ThreadLaunchInput {
                command_id: id.clone(),
                thread_id: Some(id.clone()),
                reuse_existing_thread: false,
                project_id,
                title: input.title.to_owned(),
                generate_title: false,
                title_renamed: false,
                model_selection,
                runtime_mode: runtime
                    .and_then(runtime_mode)
                    .ok_or_else(|| error("Could not start the thread: no such runtime mode"))?,
                interaction_mode: interaction_mode(interaction)
                    .ok_or_else(|| error("Could not start the thread: no such interaction mode"))?,
                workspace_strategy: workspace,
                agent_profile_id: None,
                initial_message: Some(ThreadLaunchInitialMessage {
                    message_id: Some(id.clone()),
                    scheduled_task_id: None,
                    sender_thread_id: None,
                    text: input.prompt.to_owned(),
                    attachments: Vec::new(),
                    context: None,
                    output_schema: input.output_schema.cloned(),
                }),
                imported_native_thread: None,
                created_by: "system".to_owned(),
                creation_source: "server".to_owned(),
                link_origin: None,
                delegated_from: None,
                workflow_run: Some(json!({
                    "environmentId": self.0.here,
                    "runId": input.run_id,
                    "workflow": input.workflow,
                    "step": input.step,
                })),
            })
            .await
            .map_err(failed("Could not start the thread"))?;
        let run = (launched.projection["runs"].as_array().into_iter().flatten())
            .find(|run| run["userMessageId"] == id.as_str())
            .and_then(|run| run["id"].as_str());
        let Some(run) = run else {
            return Err(error(format!(
                "Thread {} started without a turn for its first message.",
                launched.thread_id
            )));
        };
        self.show_issue(input.issue, &launched.thread_id).await;
        Ok(turn(&launched.thread_id, run))
    }

    async fn turn_result(
        &self,
        turn: &AgentTurn,
        quiet: Option<Duration>,
        references: Option<&StepReferences>,
    ) -> Result<AgentResult, WorkflowAgentError> {
        if let Some(environment) = self.elsewhere(turn.environment.as_deref()) {
            return self.0.links.result(turn, environment, quiet).await;
        }
        let thread_id = turn.thread_id.as_str();
        let shell = self.0.threads.get_thread_shell(thread_id).await;
        let Some(shell) = shell.map_err(failed("Could not read the thread"))? else {
            return Err(error(format!("Thread {thread_id} no longer exists.")));
        };
        let project_id = shell["projectId"].as_str().unwrap_or_default();
        let threads = &self.0.threads;
        // The newest turn already seen to end without the result, so quiet is not restarted by it.
        let mut quiet_since = -1;
        loop {
            let asked = wait_input(
                project_id,
                thread_id,
                Some(&turn.turn_id),
                WAIT_SLICE,
                false,
            );
            let waited = threads.wait_for_thread(&asked).await;
            let waited = waited.map_err(failed("Could not wait for the turn"))?;
            let Some(mut run) = waited.run.filter(|_| !waited.timed_out) else {
                continue;
            };
            // The agent may have ended its turn to wait for something that will wake it.
            while owes(&run) {
                let Some(quiet) = quiet else {
                    break;
                };
                let run_id = run["id"].as_str().unwrap_or_default().to_owned();
                let asked = wait_input(project_id, thread_id, Some(&run_id), quiet, true);
                let owed = threads.wait_for_thread(&asked).await;
                let owed = owed.map_err(failed("Could not wait for the turn's result"))?;
                let Some(next) = owed.run else {
                    break;
                };
                run = next;
                if !owed.timed_out {
                    continue;
                }
                // Quiet is counted from the thread's last turn, so one under way is waited out
                // first.
                let asked = wait_input(project_id, thread_id, None, WAIT_SLICE, false);
                let latest = threads.wait_for_thread(&asked).await;
                let latest = latest.map_err(failed("Could not wait for the thread"))?;
                let Some(last) = latest.run.filter(|last| last["id"] != run["id"]) else {
                    break;
                };
                let ordinal = last["ordinal"].as_i64().unwrap_or_default();
                if !latest.timed_out {
                    if ordinal <= quiet_since {
                        break;
                    }
                    quiet_since = ordinal;
                }
            }
            #[allow(clippy::cast_possible_truncation)]
            let since = turn.started_at.map(|millis| millis as i64);
            self.note_linked(thread_id, since, references).await;
            let status = run["status"].as_str().unwrap_or_default();
            if status != "completed" {
                // Interrupted or cancelled is someone stopping it; the rest is the turn dying.
                let ending = if status == "failed" {
                    "failed"
                } else {
                    "stopped"
                };
                let (usage_limited, reset_at) = if status == "failed" {
                    let records = threads.get_thread_records(thread_id).await;
                    let records = records.map_err(failed("Could not read the turn's failure"))?;
                    let run_id = run["id"].as_str().unwrap_or_default();
                    usage_limit_failure(&records.turn_items, run_id).unwrap_or((None, None))
                } else {
                    (None, None)
                };
                return Ok(AgentResult {
                    ending: ending.to_owned(),
                    detail: status.to_owned(),
                    reply: String::new(),
                    output: None,
                    usage_limited,
                    reset_at,
                });
            }
            let records = threads.get_thread_records(thread_id).await;
            let records = records.map_err(failed("Could not read the turn's reply"))?;
            let reply = subagent_result_for_run(&records, &run)["text"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            return Ok(AgentResult {
                ending: "completed".to_owned(),
                detail: String::new(),
                reply,
                output: run.get("output").map(|output| output["value"].clone()),
                usage_limited: None,
                reset_at: None,
            });
        }
    }

    async fn stop(
        &self,
        thread_id: &str,
        environment: Option<&str>,
        turn_id: Option<&str>,
    ) -> Result<String, WorkflowAgentError> {
        if let Some(environment) = self.elsewhere(environment) {
            return self
                .0
                .links
                .interrupt(thread_id, environment, turn_id)
                .await;
        }
        let shell = self.0.threads.get_thread_shell(thread_id).await;
        let Some(shell) = shell.map_err(failed("Could not read the thread"))? else {
            return Ok("ended".to_owned());
        };
        let stopped = self
            .0
            .threads
            .interrupt_thread(&ThreadManagementInterruptInput {
                project_id: shell["projectId"].as_str().unwrap_or_default().to_owned(),
                command_id: format!(
                    "workflow:interrupt:{thread_id}:{}:{}",
                    turn_id.unwrap_or_default(),
                    (self.0.clock)()
                ),
                thread_id: thread_id.to_owned(),
                run_id: turn_id.map(str::to_owned),
                reason: Some("Its workflow run was cancelled".to_owned()),
            })
            .await
            .map_err(failed("Could not stop the thread"))?;
        Ok(if stopped { "stopped" } else { "ended" }.to_owned())
    }
}

impl<P: PeerCalls + Send + Sync + 'static> WorkflowAgents for WorkflowAgentThreads<P> {
    fn start<'a>(
        &'a self,
        key: &'a str,
        run_id: &'a str,
        workflow: &'a str,
        step: &'a str,
        title: &'a str,
        prompt: &'a str,
        output_schema: Option<&'a Value>,
        model: Option<&'a AgentModel>,
        project: Option<&'a str>,
        environment: Option<&'a str>,
        thread: Option<&'a str>,
        issue: Option<&'a Value>,
        launch: Option<&'a AgentLaunch>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<AgentTurn, WorkflowAgentError>> + Send + 'a>>
    {
        self.start_step(Start {
            key,
            run_id,
            workflow,
            step,
            title,
            prompt,
            output_schema,
            model,
            project,
            environment,
            thread,
            issue,
            launch,
        })
        .boxed()
    }

    fn result<'a>(
        &'a self,
        turn: &'a AgentTurn,
        quiet_ms: Option<f64>,
        references: Option<&'a StepReferences>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<AgentResult, WorkflowAgentError>> + Send + 'a>>
    {
        let quiet = quiet_ms.map(|millis| {
            Duration::try_from_secs_f64(millis.max(0.0) / 1000.0).unwrap_or(Duration::MAX)
        });
        self.turn_result(turn, quiet, references).boxed()
    }

    fn interrupt<'a>(
        &'a self,
        thread_id: &'a str,
        environment: Option<&'a str>,
        turn_id: Option<&'a str>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<String, WorkflowAgentError>> + Send + 'a>>
    {
        self.stop(thread_id, environment, turn_id).boxed()
    }
}

#[cfg(test)]
#[path = "workflow_agent_threads_tests.rs"]
pub(crate) mod tests;
