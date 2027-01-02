//! Port of `apps/server/src/peer/RemoteDelegation.ts`: `delegate_task` to a linked environment. The
//! task's child is an ordinary thread there, launched through the link; the parent here records the
//! task like a local one, without a child thread, and a follower (`follow`) completes it when the
//! thread there ends, so the parent wakes as it would for a local child.

mod follow;
mod threads;

use std::collections::HashSet;
use std::sync::{Arc, OnceLock};

use futures::channel::mpsc;
use ortres_orchestration::thread_management_service::latest_active_run;
use ortres_shared::agent_awareness::encode_uri_component;
use ortres_shared::js_text::js_trim;
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{
    ProjectionRecordField as Field, ProjectionRecordFilter, run_ran_after,
};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use self::follow::terminal_status;
use self::threads::DelegationThreads;
use super::peer_forwarding::{Arguments, PeerForwarding, arguments};
use super::peer_mcp_client::{Sleep, tokio_sleep};
use crate::auth::pairing_grant_store::AuthMcpClientAccess;
use crate::managed_settings::RuntimeMode;
use crate::mcp::delegated_task_modes::{
    resolve_interaction_mode, resolve_runtime_mode, runtime_mode_rank, task_prompt,
};
use crate::mcp::mcp_invocation_context::{
    McpCapability, McpInvocationScope, McpThreadCaller, McpThreadInvocationScope,
    OrchestratorMcpFailure, ProviderInteractionMode,
};
use crate::mcp::orchestrator_mcp_service::{
    DelegateTaskInput, McpTarget, TaskCancelInput, stable_command_id,
};
use crate::orchestrator_runtime::run::RunningThreads;
use crate::watch_directory_replacements::AbortOnDrop;

type Result<T> = std::result::Result<T, OrchestratorMcpFailure>;

static RUNNING: OnceLock<Arc<RemoteDelegation>> = OnceLock::new();

/// A task here whose child is a thread in a linked environment.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RemoteTask {
    pub parent_thread_id: String,
    pub task_id: String,
}

pub struct RemoteDelegation {
    pub forwarding: Arc<PeerForwarding>,
    threads: Arc<dyn DelegationThreads>,
    environment_id: String,
    sleep: Sleep,
    /// Asks for a follower of a task.
    follow: mpsc::UnboundedSender<RemoteTask>,
}

fn failure(code: &'static str, message: impl Into<String>) -> OrchestratorMcpFailure {
    OrchestratorMcpFailure {
        code,
        message: message.into(),
    }
}

fn text<'a>(record: &'a Value, key: &str) -> Option<&'a str> {
    record.get(key).and_then(Value::as_str)
}

fn owned(record: &Value, key: &str) -> String {
    text(record, key).unwrap_or_default().to_owned()
}

fn rows<'a>(record: &'a Value, key: &str) -> &'a [Value] {
    record
        .get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

/// The task that a stored `subagent.updated` event recorded.
fn recorded_task(stored_events: &[Value]) -> Option<String> {
    let events = stored_events.iter().map(|stored| &stored["event"]);
    let mut tasks = events.filter(|event| event["type"] == "subagent.updated");
    text(&tasks.next()?["payload"], "id").map(str::to_owned)
}

/// `followUpOwnerRun`: the run a follow-up to a finished task belongs to. A background caller's
/// foreground run may have ended.
fn follow_up_owner_run(runs: &[Value]) -> Option<&Value> {
    latest_active_run(runs).or_else(|| {
        let ran = runs.iter().filter(|run| {
            let is_unstarted = run["status"] == "cancelled" && run["startedAt"].is_null();
            run["status"] != "queued" && !is_unstarted
        });
        ran.reduce(|latest, run| {
            if run_ran_after(run, latest) {
                run
            } else {
                latest
            }
        })
    })
}

fn modes_of(thread: &Value) -> Option<(RuntimeMode, ProviderInteractionMode)> {
    let runtime_mode = match text(thread, "runtimeMode")? {
        "approval-required" => RuntimeMode::ApprovalRequired,
        "auto-accept-edits" => RuntimeMode::AutoAcceptEdits,
        "auto" => RuntimeMode::Auto,
        "full-access" => RuntimeMode::FullAccess,
        _ => return None,
    };
    let interaction_mode = match text(thread, "interactionMode")? {
        "default" => ProviderInteractionMode::Default,
        "plan" => ProviderInteractionMode::Plan,
        _ => return None,
    };
    Some((runtime_mode, interaction_mode))
}

/// The delegation of a server without Node, once its threads run.
pub fn running() -> Option<Arc<RemoteDelegation>> {
    RUNNING.get().cloned()
}

/// Follows every open remote task until it ends, for as long as what it returns lives. `None`
/// where the links are not this process's.
pub fn start(threads: &Arc<RunningThreads>, environment_id: String) -> Option<AbortOnDrop> {
    let (links, peers) = super::rpc::peers()?;
    let management = threads.runtime.threads.management();
    let forwarding = PeerForwarding {
        peers,
        links,
        threads: management,
        now: Arc::new(crate::owned_tables::now_millis),
    };
    let (delegation, asked) = make(
        Arc::new(forwarding),
        Arc::new(Arc::clone(threads)),
        environment_id,
        tokio_sleep(),
    );
    RUNNING.set(Arc::clone(&delegation)).ok()?;
    let following = tokio::spawn(follow::follow_all(delegation, asked));
    Some(AbortOnDrop(following))
}

fn make(
    forwarding: Arc<PeerForwarding>,
    threads: Arc<dyn DelegationThreads>,
    environment_id: String,
    sleep: Sleep,
) -> (Arc<RemoteDelegation>, mpsc::UnboundedReceiver<RemoteTask>) {
    let (follow, asked) = mpsc::unbounded();
    let delegation = RemoteDelegation {
        forwarding,
        threads,
        environment_id,
        sleep,
        follow,
    };
    (Arc::new(delegation), asked)
}

/// What `delegate` starts there.
struct Launch {
    parent: ThreadRecords,
    run_id: String,
    node_id: String,
    model_selection: Value,
    runtime_mode: Option<RuntimeMode>,
    interaction_mode: Option<ProviderInteractionMode>,
    project_id: String,
}

impl RemoteDelegation {
    fn follow_one(&self, parent_thread_id: &str, task_id: &str) {
        let task = RemoteTask {
            parent_thread_id: parent_thread_id.to_owned(),
            task_id: task_id.to_owned(),
        };
        // Fails only once the server stops, and the next start follows every open task.
        self.follow.unbounded_send(task).ok();
    }

    /// The parent's thread record, and the task's row. Never the parent's whole task list: a
    /// parent can have thousands.
    async fn read_task(
        &self,
        task: &RemoteTask,
    ) -> std::result::Result<(Value, Option<Value>), String> {
        let filter = ProjectionRecordFilter {
            subagent_ids: Some(vec![task.task_id.clone()]),
            ..ProjectionRecordFilter::default()
        };
        let fields = [Field::Subagents];
        let records = self
            .threads
            .records(&task.parent_thread_id, &fields, filter);
        let records = records.await?;
        Ok((records.thread, records.subagents.into_iter().next()))
    }

    /// The peer's project with this thread's repository, or the one the caller named.
    async fn resolve_remote_project(
        &self,
        scope: &McpInvocationScope,
        environment_id: &str,
        parent_project_id: &str,
        requested: Option<&str>,
    ) -> Result<String> {
        if let Some(requested) = requested {
            return Ok(requested.to_owned());
        }
        let Some(key) = self.threads.repository_key(parent_project_id).await else {
            return Err(failure(
                "target_required",
                "Pass target.projectId: this thread's project has no repository to match there.",
            ));
        };
        let mut matches: Vec<Value> = Vec::new();
        let mut cursor = json!(0);
        while !cursor.is_null() {
            let page = arguments(json!({ "cursor": cursor, "limit": 100 }));
            let listed = self
                .forwarding
                .call(scope, "t3_project_list", environment_id, page)
                .await?;
            let same = rows(&listed, "projects").iter().filter(|project| {
                project["repositoryIdentity"]["canonicalKey"].as_str() == Some(&key)
            });
            matches.extend(same.cloned());
            cursor = listed["nextCursor"].clone();
        }
        match matches.as_slice() {
            [project] => Ok(owned(project, "id")),
            [] => Err(failure(
                "invalid_request",
                format!(
                    "No project there has this repository ({key}). Pass target.projectId; t3_project_list with this environmentId lists them. To bring the repository there, use t3_project_clone and then t3_project_create with this environmentId."
                ),
            )),
            several => {
                let named: Vec<String> = several
                    .iter()
                    .map(|project| {
                        format!("{} ({})", owned(project, "title"), owned(project, "id"))
                    })
                    .collect();
                Err(failure(
                    "invalid_request",
                    format!(
                        "Several projects there have this repository: {}. Pass target.projectId.",
                        named.join(", ")
                    ),
                ))
            }
        }
    }

    /// The instance there of the driver the caller named, preferring the one this thread runs on,
    /// as a task here does.
    async fn resolve_remote_instance(
        &self,
        scope: &McpInvocationScope,
        environment_id: &str,
        driver_kind: &str,
        requested: Option<&str>,
        inherited: &str,
    ) -> Result<String> {
        let listed = self
            .forwarding
            .call(
                scope,
                "orchestrator_capabilities",
                environment_id,
                Arguments::new(),
            )
            .await?;
        let providers = rows(&listed, "providers");
        let is_instance =
            |provider: &&Value, id: &str| text(provider, "providerInstanceId") == Some(id);
        if let Some(requested) = requested {
            let named = providers.iter().find(|it| is_instance(it, requested));
            let driver = named.and_then(|named| text(named, "driverKind"));
            return match driver.filter(|driver| *driver != driver_kind) {
                Some(driver) => Err(failure(
                    "invalid_request",
                    format!(
                        "Provider instance {requested} there uses driver {driver}, not {driver_kind}."
                    ),
                )),
                None => Ok(requested.to_owned()),
            };
        }
        let candidates: Vec<&Value> = providers
            .iter()
            .filter(|provider| {
                text(provider, "driverKind") == Some(driver_kind)
                    && provider["canRunChildTask"] == true
            })
            .collect();
        let preferred = candidates.iter().find(|it| is_instance(it, inherited));
        let chosen = preferred.or_else(|| candidates.first()).ok_or_else(|| {
            failure(
                "provider_unavailable",
                format!(
                    "No instance of driver {driver_kind} there can run a child task. orchestrator_capabilities with this environmentId lists its providers."
                ),
            )
        })?;
        Ok(owned(chosen, "providerInstanceId"))
    }

    /// Every check of `delegate`, in its order.
    async fn plan(
        &self,
        caller: McpThreadInvocationScope<'_>,
        input: &DelegateTaskInput,
        target: &McpTarget,
        environment_id: &str,
    ) -> Result<Launch> {
        let (scope, thread) = (caller.scope, caller.thread);
        let filter = ProjectionRecordFilter::default();
        let parent = self
            .threads
            .records(&thread.thread_id, &[Field::Runs], filter)
            .await
            .map_err(|_| failure("thread_not_found", "The calling thread was not found."))?;
        let run = latest_active_run(&parent.runs)
            .filter(|run| text(run, "providerInstanceId") == Some(&thread.provider_instance_id))
            .and_then(|run| Some((text(run, "id")?, text(run, "rootNodeId")?)));
        let Some((run_id, node_id)) = run.map(|(run, node)| (run.to_owned(), node.to_owned()))
        else {
            return Err(failure(
                "parent_not_active",
                "Delegated tasks require an active run owned by this MCP provider session.",
            ));
        };
        // A worktree there would branch from a commit this checkout has and the other may not, so
        // a remote task runs in that project's checkout.
        if input.worktree {
            return Err(failure(
                "invalid_request",
                "A task in a linked environment runs in that project's checkout; isolation \"worktree\" is not supported there. Omit isolation, or use t3_thread_launch with environmentId and a worktree workspaceStrategy.",
            ));
        }
        // The provider and model inherit as they do for a task here. Another provider there has no
        // model to inherit, so the caller names one.
        let inherited = &parent.thread["modelSelection"];
        let inherited_instance = text(inherited, "instanceId").unwrap_or_default();
        let requested = target.provider_instance_id.as_deref();
        let instance_id = match target.driver_kind.as_deref() {
            None => requested.unwrap_or(inherited_instance).to_owned(),
            Some(driver) => {
                self.resolve_remote_instance(
                    scope,
                    environment_id,
                    driver,
                    requested,
                    inherited_instance,
                )
                .await?
            }
        };
        let inherits = instance_id == inherited_instance;
        let inherited_model = text(inherited, "model").filter(|_| inherits);
        let Some(model) = target.model.as_deref().or(inherited_model) else {
            return Err(failure(
                "target_required",
                "Pass target.model from orchestrator_capabilities with this environmentId.",
            ));
        };
        let options = match &target.options {
            Some(options) => Some(json!(options)),
            None if inherited_model == Some(model) => inherited.get("options").cloned(),
            None => None,
        };
        let mut model_selection = json!({ "instanceId": instance_id, "model": model });
        if let Some(options) = options {
            model_selection["options"] = options;
        }
        // Send the caller's modes rather than leaving the other side to fall back to its project
        // defaults. The link's access caps how broad the child may be there.
        let Some((runtime, interaction)) = modes_of(&parent.thread) else {
            return Err(failure(
                "orchestration_error",
                "The calling thread has modes this server cannot read.",
            ));
        };
        let mut runtime_mode = resolve_runtime_mode(runtime, input.runtime_mode, None)?;
        let interaction_mode = resolve_interaction_mode(interaction, input.interaction_mode)?;
        let link_access = self
            .forwarding
            .link(environment_id)
            .await
            .ok()
            .flatten()
            .and_then(|link| AuthMcpClientAccess::parse(&link.access));
        let ceiling = match link_access {
            Some(AuthMcpClientAccess::ApprovalRequired) => Some(RuntimeMode::ApprovalRequired),
            Some(AuthMcpClientAccess::AutoAcceptEdits) => Some(RuntimeMode::AutoAcceptEdits),
            Some(AuthMcpClientAccess::Auto) => Some(RuntimeMode::Auto),
            Some(AuthMcpClientAccess::FullAccess) => Some(RuntimeMode::FullAccess),
            Some(AuthMcpClientAccess::ReadOnly) | None => None,
        };
        if let Some(ceiling) = ceiling
            && runtime_mode_rank(runtime_mode) > runtime_mode_rank(ceiling)
        {
            runtime_mode = ceiling;
        }
        let project_id = self
            .resolve_remote_project(
                scope,
                environment_id,
                text(&parent.thread, "projectId").unwrap_or_default(),
                target.project_id.as_deref(),
            )
            .await?;
        Ok(Launch {
            run_id,
            node_id,
            model_selection,
            runtime_mode: Some(runtime_mode),
            interaction_mode: Some(interaction_mode),
            project_id,
            parent,
        })
    }

    /// Answers the id of the recorded task.
    pub async fn delegate(
        &self,
        caller: McpThreadInvocationScope<'_>,
        input: &DelegateTaskInput,
        target: &McpTarget,
        environment_id: &str,
    ) -> Result<String> {
        let launch = self.plan(caller, input, target, environment_id).await?;
        let (scope, thread_id) = (caller.scope, caller.thread.thread_id.as_str());
        // One key for the launch there and the record here, so a retry finds both. Both are scoped
        // to the provider session, as every key a caller passes is: the forwarder scopes the
        // launch's, and the record's names it.
        let key = input.client_request_id.clone();
        let key = key.unwrap_or_else(|| Uuid::new_v4().to_string());
        let task = task_prompt(&input.task, input.role.as_deref());
        let parent = &launch.parent.thread;
        let title = json!(input.title.as_deref().or_else(|| text(parent, "title")));
        let mut request = arguments(json!({
            "projectId": launch.project_id,
            "title": title,
            "modelSelection": launch.model_selection,
            "message": task,
            "clientRequestId": format!("delegate:{thread_id}:{key}"),
            // The thread there shows it is this thread's subagent, with a way back.
            "delegatedFrom": {
                "environmentId": self.environment_id,
                "threadId": parent["id"],
                "title": parent["title"],
            },
        }));
        if let Some(mode) = launch.runtime_mode {
            request.insert("runtimeMode".to_owned(), json!(mode.as_str()));
        }
        if let Some(mode) = launch.interaction_mode {
            request.insert("interactionMode".to_owned(), json!(mode.as_str()));
        }
        let launched = self
            .forwarding
            .call(scope, "t3_thread_launch", environment_id, request)
            .await?;
        let link = self.forwarding.link(environment_id).await.ok().flatten();
        let label = link.map_or_else(|| environment_id.to_owned(), |link| link.label);
        let mut remote = json!({
            "environmentId": environment_id,
            "threadId": launched["threadId"],
            "label": label,
            "title": title,
        });
        if !launched["runId"].is_null() {
            remote["runId"] = launched["runId"].clone();
        }
        let command_id = stable_command_id(scope, &key, "remote-delegate", None);
        let mut command = json!({
            "type": "delegated_task.remote.request",
            "commandId": command_id,
            "parentThreadId": thread_id,
            "parentRunId": launch.run_id,
            "parentNodeId": launch.node_id,
            "task": task,
            // The driver runs there; this side only labels the task with it.
            "driver": "remote",
            "modelSelection": launched["modelSelection"],
            "remoteChild": remote,
            "completionWake": if input.wait { "settled_only" } else { "always" },
        });
        if let Some(title) = &input.title {
            command["title"] = json!(title);
        }
        let recorded = match self.threads.dispatch(command).await {
            Ok(recorded) => recorded,
            Err(cause) => {
                tracing::warn!(thread_id, %cause, "remote-delegation.record-failed");
                // Nothing here follows a thread the task was never recorded for, so stop it there.
                // A crash between the launch and this record still leaves it running there until a
                // retry with the same clientRequestId records it.
                let instance_id = &caller.thread.provider_instance_id;
                let there = self.follow_scope(thread_id, instance_id, &remote);
                if let Err(error) = self.stop_there(&there, &remote, "stop", None).await {
                    tracing::warn!(thread_id, error = %error.message, "remote-delegation.stop-failed");
                }
                let message = "Unable to record the delegated task.";
                return Err(failure("orchestration_error", message));
            }
        };
        let task_id = match recorded_task(&recorded) {
            Some(task_id) => Some(task_id),
            // A replayed request recorded the task the first time.
            None => {
                let is_it = |task: &Value| task["remoteChild"]["threadId"] == remote["threadId"];
                self.find_task(thread_id, is_it).await
            }
        };
        let task_id = task_id.ok_or_else(|| {
            failure(
                "orchestration_error",
                "The delegated task was not recorded.",
            )
        })?;
        self.follow_one(thread_id, &task_id);
        Ok(task_id)
    }

    async fn find_task(&self, thread_id: &str, is_it: impl Fn(&Value) -> bool) -> Option<String> {
        let filter = ProjectionRecordFilter::default();
        let fields = [Field::Subagents];
        let records = self
            .threads
            .records(thread_id, &fields, filter)
            .await
            .ok()?;
        let task = records.subagents.iter().find(|task| is_it(task))?;
        Some(owned(task, "id"))
    }

    /// A `t3_thread_send` there that started or queued a run on the thread of one of this thread's
    /// tasks that has its result: like a follow-up to a finished child here, that run is a new
    /// task, whose id the send returns. Any other send is returned as it came.
    pub async fn follow_up(
        &self,
        scope: &McpInvocationScope,
        environment_id: &str,
        request: &Arguments,
        sent: Value,
    ) -> Result<Value> {
        // A steer joins a run that is already some task's, or no one's.
        let is_new = matches!(text(&sent, "delivery"), Some("started" | "queued"));
        let Some(thread) = scope.thread.as_ref().filter(|_| is_new) else {
            return Ok(sent);
        };
        let parent_thread_id = thread.thread_id.as_str();
        let fields = [Field::Runs, Field::Subagents];
        let filter = ProjectionRecordFilter::default();
        let parent = self
            .threads
            .records(parent_thread_id, &fields, filter)
            .await;
        let Ok(parent) = parent else {
            return Ok(sent);
        };
        let is_there = |task: &Value| {
            let remote = &task["remoteChild"];
            text(remote, "environmentId") == Some(environment_id)
                && remote["threadId"] == sent["threadId"]
        };
        let mut finished = parent.subagents.iter();
        let finished = finished.find(|task| is_there(task) && !task["result"].is_null());
        let finished = finished.filter(|task| !task["model"].is_null());
        let owner = follow_up_owner_run(&parent.runs).filter(|run| !run["rootNodeId"].is_null());
        let (Some(finished), Some(owner)) = (finished, owner) else {
            return Ok(sent);
        };
        let message = request.get("message").and_then(Value::as_str);
        let message = message.unwrap_or_default();
        // The message id there is the send's, so a retry that reached the same send records once.
        let command_id = format!(
            "command:remote-followup:{}:{}:{}",
            encode_uri_component(parent_thread_id),
            encode_uri_component(environment_id),
            encode_uri_component(text(&sent, "messageId").unwrap_or_default()),
        );
        let mut command = json!({
            "type": "delegated_task.remote.request",
            "commandId": command_id,
            "parentThreadId": parent_thread_id,
            "parentRunId": owner["id"],
            "parentNodeId": owner["rootNodeId"],
            "task": js_trim(message),
            "driver": finished["driver"],
            "modelSelection": {
                "instanceId": finished["providerInstanceId"],
                "model": finished["model"],
            },
            "remoteChild": {
                "environmentId": environment_id,
                "threadId": sent["threadId"],
                "label": finished["remoteChild"]["label"],
                "runId": sent["runId"],
            },
            "completionWake": "always",
        });
        if !finished["title"].is_null() {
            command["title"] = finished["title"].clone();
        }
        let recorded = self.threads.dispatch(command).await.map_err(|cause| {
            tracing::warn!(parent_thread_id, %cause, "remote-delegation.followup-record-failed");
            let message = if request.contains_key("clientRequestId") {
                "The message was sent, but its task was not recorded; send it again with the same clientRequestId to record it."
            } else {
                "The message was sent, but its task was not recorded; read the thread for its answer instead of sending it again."
            };
            failure("orchestration_error", message)
        })?;
        let task_id = match recorded_task(&recorded) {
            Some(task_id) => Some(task_id),
            // A replayed request recorded the task the first time.
            None => {
                let is_it =
                    |task: &Value| is_there(task) && task["remoteChild"]["runId"] == sent["runId"];
                self.find_task(parent_thread_id, is_it).await
            }
        };
        let Some(task_id) = task_id else {
            return Ok(sent);
        };
        self.follow_one(parent_thread_id, &task_id);
        let mut sent = sent;
        sent["taskId"] = json!(task_id);
        Ok(sent)
    }

    /// Stops the task's thread there, then completes it here as cancelled. A task that already has
    /// its result keeps it; its thread there is still stopped, as cancelling a local task stops
    /// follow-up work on its child.
    pub async fn cancel(
        &self,
        caller: McpThreadInvocationScope<'_>,
        task: &Value,
        input: &TaskCancelInput,
    ) -> Result<Value> {
        let remote = &task["remoteChild"];
        let followed = RemoteTask {
            parent_thread_id: owned(task, "threadId"),
            task_id: owned(task, "id"),
        };
        let thread = caller.thread;
        let there = self.follow_scope(&thread.thread_id, &thread.provider_instance_id, remote);
        // A later cancel stops what started there since; a retry of this one, nothing new.
        let key = input.client_request_id.clone();
        let key = format!(
            "cancel:{}:{}",
            encode_uri_component(&caller.scope.request_namespace),
            key.unwrap_or_else(|| Uuid::new_v4().to_string()),
        );
        let reason = input.reason.as_deref();
        let stopped = self.stop_there(&there, remote, &key, reason).await;
        let stop_count = remote["stopCount"].as_i64();
        let answer = |status: &str| json!({ "taskId": task["id"], "status": status });
        if let Some(result) = text(task, "result") {
            // Best effort: the result stands whether or not the stop gets there.
            let status = terminal_status(text(task, "status").unwrap_or_default());
            let recorded = match stopped {
                Ok(()) => {
                    let end = End {
                        status,
                        result,
                        stopped_there: Some("stopped"),
                        stop_count,
                        executed_model: None,
                    };
                    self.complete(&followed, end).await
                }
                Err(error) => Err(error.message),
            };
            if let Err(cause) = recorded {
                tracing::warn!(task_id = %followed.task_id, %cause, "remote-delegation.stop-failed");
            }
            return Ok(answer(status));
        }
        // A link that is gone or a machine that is down still cancels the task here; its follower
        // keeps trying to stop it there, across restarts.
        let cancelled = reason.map_or_else(
            || "Cancelled.".to_owned(),
            |reason| format!("Cancelled: {reason}"),
        );
        let (result, stopped_there) = match stopped {
            Ok(()) => (cancelled, Some("stopped")),
            Err(error) => {
                let label = text(remote, "label").unwrap_or_default();
                let unstopped = format!(
                    "{cancelled} It could not be stopped in {label} and may still run there: {}",
                    error.message
                );
                (unstopped, None)
            }
        };
        let end = End {
            status: "cancelled",
            result: &result,
            stopped_there,
            stop_count,
            executed_model: None,
        };
        self.complete(&followed, end).await.map_err(|cause| {
            tracing::warn!(task_id = %followed.task_id, %cause, "remote-delegation.cancel-record-failed");
            failure("orchestration_error", "Unable to record the cancellation.")
        })?;
        Ok(answer("cancel_requested"))
    }

    /// The status of the task's run there, or `None` when it cannot be read: an unreachable
    /// machine reads as no news rather than failing the read here.
    pub async fn run_status(
        &self,
        caller: McpThreadInvocationScope<'_>,
        task: &Value,
    ) -> Option<String> {
        let remote = &task["remoteChild"];
        let run_id = text(remote, "runId")?;
        let thread = caller.thread;
        let there = self.follow_scope(&thread.thread_id, &thread.provider_instance_id, remote);
        let input = json!({ "threadId": remote["threadId"], "limit": 1, "runLimit": 50 });
        let environment_id = text(remote, "environmentId")?;
        let read = self.forwarding.read_thread(&there, environment_id, input);
        let read = read.await.ok()?;
        let mut runs = rows(&read, "recentRuns").iter();
        let run = runs.find(|run| text(run, "runId") == Some(run_id))?;
        text(run, "status").map(str::to_owned)
    }

    /// Completes the task here with its thread there's final state. Each attempt is its own
    /// command, so a failed one never blocks the next; a report refused because the task already
    /// has its result (a cancel, a Stop or an earlier report) is done.
    async fn complete(&self, task: &RemoteTask, end: End<'_>) -> std::result::Result<(), String> {
        let mut command = Map::new();
        let mut set = |key: &str, value: Value| command.insert(key.to_owned(), value);
        let attempt = Uuid::new_v4();
        set("type", json!("delegated_task.remote.complete"));
        set(
            "commandId",
            json!(format!(
                "command:remote-task-complete:{}:{attempt}",
                task.task_id
            )),
        );
        set("parentThreadId", json!(task.parent_thread_id));
        set("taskId", json!(task.task_id));
        set("status", json!(end.status));
        set("result", json!(end.result));
        if let Some(stopped_there) = end.stopped_there {
            set("stoppedThere", json!(stopped_there));
        }
        if let Some(stop_count) = end.stop_count {
            set("stopCount", json!(stop_count));
        }
        if let Some(executed_model) = end.executed_model {
            set("executedModel", json!(executed_model));
        }
        let Err(error) = self.threads.dispatch(Value::Object(command)).await else {
            return Ok(());
        };
        let (_, task) = self.read_task(task).await?;
        match task {
            Some(task) if !task["result"].is_null() => Ok(()),
            _ => Err(error),
        }
    }

    /// How this environment reaches a task's thread there: as the parent thread, under one
    /// namespace per parent, so a stop sent again after a restart or a dropped route is recorded
    /// there once.
    fn follow_scope(
        &self,
        parent_thread_id: &str,
        provider_instance_id: &str,
        remote: &Value,
    ) -> McpInvocationScope {
        let remote_thread_id = text(remote, "threadId").unwrap_or_default();
        McpInvocationScope {
            environment_id: self.environment_id.clone(),
            capabilities: HashSet::from([McpCapability::Orchestration]),
            issued_at: 0.0,
            request_namespace: format!("remote-task:{parent_thread_id}"),
            thread: Some(McpThreadCaller {
                thread_id: parent_thread_id.to_owned(),
                provider_session_id: format!("remote-task:{remote_thread_id}"),
                provider_instance_id: provider_instance_id.to_owned(),
                subagent: false,
            }),
            client: None,
            linked_environments: None,
            runtime_mode_ceiling: None,
            workflows: false,
            origin: None,
            forge: None,
        }
    }

    /// Stops the task's own thread there as its Stop button does: its running turn, queued
    /// messages, pull request watches and delegated tasks. `key` names the stop (the follower
    /// sends one, each cancel its own), and each is recorded there once however often it is sent.
    async fn stop_there(
        &self,
        scope: &McpInvocationScope,
        remote: &Value,
        key: &str,
        reason: Option<&str>,
    ) -> Result<()> {
        let thread_id = text(remote, "threadId").unwrap_or_default();
        let mut input = json!({
            "threadId": thread_id,
            "stop": true,
            "clientRequestId": format!("{key}:{thread_id}"),
        });
        if let Some(reason) = reason {
            input["reason"] = json!(reason);
        }
        let environment_id = text(remote, "environmentId").unwrap_or_default();
        let stopped = self
            .forwarding
            .interrupt_thread(scope, environment_id, input);
        stopped.await.map(drop)
    }
}

/// The final state of a task. `stopped_there` records that nothing is left to stop there, even on a
/// task that already has its result.
struct End<'a> {
    status: &'a str,
    result: &'a str,
    stopped_there: Option<&'static str>,
    stop_count: Option<i64>,
    executed_model: Option<&'a str>,
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
pub(crate) mod tests;
