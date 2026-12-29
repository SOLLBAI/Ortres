//! The running `ScheduledTaskService` of `ortresd`, the one scheduler and writer of the
//! `scheduled_task*` tables once Node asked for it (apps/server/src/ortresd/OrtresdScheduledTasks.ts).
//! Node keeps the webhook route, the projects and the secrets; this asks it for those. The threads
//! of a run are asked of the process that runs them: this one ([`LocalThreads`]), or else Node.
//!
//! The service has a thread of its own: its SQLite calls may wait for Node's write lock, and a
//! request a client dropped still runs to its end there.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::{BoxStream, StreamExt};
use futures::{FutureExt, future, stream};
use jiff::tz::TimeZone;
use ortres_forge::node_calls::NodeCalls;
use ortres_orchestration::orchestrator::{dispatch_mode_limit, with_dispatch_mode_limit};
use ortres_orchestration::sql_client::SqlClient;
use ortres_orchestration::thread_launch_service::ThreadLaunchInput;
use ortres_orchestration::thread_management_service::{
    ThreadManagementSendInput, ThreadManagementWaitInput, is_terminal_run_status,
};
use ortres_protocol::{Failure, Router};
use ortres_store::control_reads::ControlReadError;
use ortres_store::thread_records::records::{ThreadRecords, get_thread_records};
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::OnceCell;

use crate::managed_settings::make_managed_settings::unmanaged_settings;
use crate::node_dispatch::dispatch_within;
use crate::orchestrator_runtime::run;
use crate::owned_tables::OwnedTables;
use crate::payload_signer::base64url_decode;
use crate::policy::managed_policy::ManagedPolicy;
use crate::policy::managed_providers::unmanaged_providers;
use crate::scheduled_tasks::scheduled_task_service::{
    ScheduledTaskFolders, ScheduledTaskSecrets, ScheduledTaskService, ScheduledTaskServices,
    ScheduledTaskThreads, SendFailure, WebhookTriggerRequest, WebhookTriggerResult, rpc,
};
use crate::webhook_template::WebhookRequest;

/// `Scheduler.ts`'s tick. A test's stand-in for Node paces the ticks itself.
const TICK: Duration = if cfg!(test) {
    Duration::from_millis(10)
} else {
    Duration::from_secs(5)
};
/// How long an ordinary question to Node may take.
const ANSWER: Duration = Duration::from_secs(30);
/// A launch prepares worktrees, which no deadline of ours should cut short.
const DISPATCH: Duration = Duration::from_secs(60 * 60);
/// A Node that stopped answering is usually one being shut down, taking this process with it.
/// Its run then stays `running`, and the next start records it as interrupted, as Node does.
const NODE_GONE_GRACE: Duration = Duration::from_secs(60);
/// The pause before an unanswered dispatch is asked again.
const ASK_AGAIN: Duration = if cfg!(test) {
    Duration::from_millis(10)
} else {
    Duration::from_secs(1)
};
/// How long a stop waits for the runs under way. One that takes longer is recorded as interrupted
/// by the next start.
const STOP_TIMEOUT: Duration = Duration::from_secs(3);
const UNANSWERED: &str = "The server did not answer while the task was starting.";

pub static SCHEDULED_TASKS: Host = Host {
    hosted: OnceCell::const_new(),
};

/// The threads that ortresd runs itself. A repeat with the same command id is applied once, also
/// when Node was asked first: both lead to the same receipts.
pub trait LocalThreads: Send + Sync {
    /// Answers the id of the launched thread.
    fn launch(
        self: Arc<Self>,
        input: ThreadLaunchInput,
    ) -> BoxFuture<'static, Result<String, String>>;

    fn send(
        self: Arc<Self>,
        input: ThreadManagementSendInput,
    ) -> BoxFuture<'static, Result<(), SendFailure>>;
}

/// `None` while this process does not run the threads.
pub type FindLocalThreads = Arc<dyn Fn() -> Option<Arc<dyn LocalThreads>> + Send + Sync>;

#[derive(Clone)]
pub struct Hosted {
    pub service: Arc<ScheduledTaskService>,
    runtime: Handle,
}

impl Hosted {
    /// Runs `work` to its end on the service's thread, also when the caller goes away.
    pub async fn run<T, F>(
        &self,
        work: impl FnOnce(Arc<ScheduledTaskService>) -> F,
    ) -> Result<T, Failure>
    where
        T: Send + 'static,
        F: Future<Output = T> + Send + 'static,
    {
        self.runtime
            .spawn(work(Arc::clone(&self.service)))
            .await
            .map_err(|error| Failure::Die(json!(error.to_string())))
    }
}

pub struct Host {
    hosted: OnceCell<Hosted>,
}

impl Host {
    /// `None` until Node asked: a client's request is Node's to forward until then.
    pub fn get(&self) -> Option<Hosted> {
        self.hosted.get().cloned()
    }

    /// Takes the tables over, recovers interrupted runs and starts the ticks. Fails with
    /// `OrtresdDefer`, and Node keeps them, when the database is not this build's.
    pub async fn activate(
        &self,
        tables: &OwnedTables,
        node: Arc<NodeCalls>,
        local: FindLocalThreads,
        policy: &Value,
    ) -> Result<(), Failure> {
        self.hosted
            .get_or_try_init(|| async {
                let inputs = NodeInputs {
                    node,
                    sql: tables.connect().await?,
                    local,
                    runtime: Handle::current(),
                };
                start(inputs, managed_policy(policy)).await
            })
            .await
            .map(|_| ())
    }

    /// Starts no more runs, and lets those under way write their records. To call before the
    /// threads stop: a run that finds them stopped would be lost.
    pub async fn stop(&self) {
        let Some(hosted) = self.get() else {
            return;
        };
        let closed = hosted.run(async move |service| service.close().await);
        if tokio::time::timeout(STOP_TIMEOUT, closed).await.is_err() {
            tracing::warn!("a scheduled task was still starting when ortresd stopped");
        }
    }
}

/// What the service reads of Node's `ManagedPolicy`: the document and summary it sent.
fn managed_policy(payload: &Value) -> ManagedPolicy {
    let present = |key: &str| payload.get(key).filter(|value| !value.is_null()).cloned();
    ManagedPolicy {
        path: String::new(),
        document: present("document"),
        settings: unmanaged_settings(),
        providers: unmanaged_providers(),
        summary: present("summary"),
    }
}

async fn start(inputs: NodeInputs, policy: ManagedPolicy) -> Result<Hosted, Failure> {
    let (ready, started) = tokio::sync::oneshot::channel();
    let thread = std::thread::Builder::new().name("scheduled-tasks".to_owned());
    let spawned = thread.spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => {
                tracing::error!(%error, "Could not start the scheduled task thread");
                return;
            }
        };
        runtime.block_on(async move {
            let node = Arc::clone(&inputs.node);
            let services = services(inputs, policy);
            let service = Arc::new(ScheduledTaskService::layer(services).await);
            let hosted = Hosted {
                service: Arc::clone(&service),
                runtime: Handle::current(),
            };
            if ready.send(hosted).is_err() {
                return;
            }
            future::join(
                ticks(&node, || service.run_due_tasks()),
                ticks(&node, || service.dispatch_pending_webhooks()),
            )
            .await;
        });
    });
    let failed = |error: String| Failure::Die(json!(error));
    spawned.map_err(|error| failed(error.to_string()))?;
    started.await.map_err(|error| failed(error.to_string()))
}

/// One source of the scheduler. It waits while Node cannot be asked, so that no run is recorded
/// as failed only because the server is not there yet.
async fn ticks<E, F>(node: &NodeCalls, tick: impl Fn() -> F)
where
    E: std::fmt::Debug,
    F: Future<Output = Result<(), E>>,
{
    loop {
        if node
            .call("scheduledTaskReady", json!({}), ANSWER)
            .await
            .is_ok()
        {
            match AssertUnwindSafe(tick()).catch_unwind().await {
                Ok(Ok(())) => {}
                Ok(Err(cause)) => tracing::warn!(?cause, "Scheduled task tick failed"),
                // The next tick still runs.
                Err(_) => tracing::error!("Scheduled task tick panicked"),
            }
        }
        tokio::time::sleep(TICK).await;
    }
}

fn services(inputs: NodeInputs, policy: ManagedPolicy) -> ScheduledTaskServices {
    let node = Arc::clone(&inputs.node);
    let inputs = Arc::new(inputs);
    ScheduledTaskServices {
        sql: inputs.sql.clone(),
        threads: inputs.clone(),
        folders: inputs.clone(),
        secrets: inputs,
        scheduler: None,
        policy: Arc::new(policy),
        webhook_origin: Arc::new(move || {
            let node = Arc::clone(&node);
            async move {
                let answer = node.call("scheduledTaskWebhookOrigin", json!({}), ANSWER);
                let answer = answer.await.ok()?;
                answer["relayHookBaseUrl"].as_str().map(str::to_owned)
            }
            .boxed()
        }),
        clock: Arc::new(crate::owned_tables::now_millis),
        time_zone: TimeZone::system(),
    }
}

/// The other services of the server, most of which Node holds; threads are read from the database.
struct NodeInputs {
    node: Arc<NodeCalls>,
    sql: SqlClient,
    local: FindLocalThreads,
    /// The server's: what a launch starts must not end with the service's thread.
    runtime: Handle,
}

impl NodeInputs {
    /// Runs `work` on the threads of this process. A command that began goes on to its end.
    async fn on_server<T, E>(
        &self,
        work: BoxFuture<'static, Result<T, E>>,
        cut: impl FnOnce(String) -> E,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: Send + 'static,
    {
        // A task does not inherit the caller's limit.
        let work = match dispatch_mode_limit() {
            Some(limit) => with_dispatch_mode_limit(limit, work).boxed(),
            None => work,
        };
        let ran = self.runtime.spawn(work).await;
        ran.unwrap_or_else(|error| Err(cut(error.to_string())))
    }

    /// Node answers a refusal as a value, so an error here means it was not heard from. It may
    /// still have applied the command, so it is asked again with the same ids, which its
    /// receipts apply only once.
    async fn dispatch(&self, op: &str, input: Value) -> Result<Value, String> {
        let mut give_up = None;
        loop {
            let refusal = match dispatch_within(&self.node, op, input.clone(), DISPATCH).await {
                Ok(answer) => return Ok(answer),
                Err(refusal) => refusal,
            };
            let now = tokio::time::Instant::now();
            let deadline = *give_up.get_or_insert_with(|| {
                tracing::warn!(%refusal, "Node did not answer a scheduled launch");
                now + NODE_GONE_GRACE
            });
            if now >= deadline {
                return Err(UNANSWERED.to_owned());
            }
            tokio::time::sleep(ASK_AGAIN).await;
        }
    }

    /// Silence is no answer either way: the save that asked fails.
    async fn folder(&self, project_id: &str, fact: &str) -> Result<bool, String> {
        let payload = json!({ "projectId": project_id });
        let answer = self
            .node
            .call("scheduledTaskProjectFolder", payload, ANSWER);
        match answer.await {
            Ok(answer) => Ok(answer[fact] == true),
            Err(_) => Err("The server did not answer about the project's folder.".to_owned()),
        }
    }

    async fn records(
        &self,
        thread_id: &str,
        fields: &[ProjectionRecordField],
        filter: &ProjectionRecordFilter,
    ) -> Result<Option<ThreadRecords>, String> {
        let read = self
            .sql
            .read(|connection| get_thread_records(connection, thread_id, fields, filter))
            .await;
        match read {
            Ok(records) => Ok(Some(records)),
            Err(ControlReadError::ThreadNotFound(_)) => Ok(None),
            Err(ControlReadError::Read(_)) => Err(format!("Could not read thread {thread_id}.")),
        }
    }
}

/// `ThreadLaunchInput` as Node's `launch` takes it, of the fields a scheduled task sets.
fn launch_payload(input: &ThreadLaunchInput) -> Value {
    let mut payload = json!({
        "commandId": input.command_id,
        "projectId": input.project_id,
        "title": input.title,
        "modelSelection": input.model_selection,
        "runtimeMode": input.runtime_mode.as_str(),
        "interactionMode": input.interaction_mode.as_str(),
        "workspaceStrategy": input.workspace_strategy,
        "createdBy": input.created_by,
        "creationSource": input.creation_source,
    });
    if let Some(message) = &input.initial_message {
        payload["initialMessage"] = json!({
            "messageId": message.message_id,
            "scheduledTaskId": message.scheduled_task_id,
            "text": message.text,
        });
    }
    payload
}

impl ScheduledTaskThreads for NodeInputs {
    fn are_ready(&self) -> bool {
        // While Node is there it launches what this process cannot.
        !self.node.answers_here() || (self.local)().is_some()
    }

    fn launch(&self, input: ThreadLaunchInput) -> BoxFuture<'_, Result<String, String>> {
        async move {
            if let Some(threads) = (self.local)() {
                return self.on_server(threads.launch(input), |cut| cut).await;
            }
            let payload = launch_payload(&input);
            let answer = self.dispatch("scheduledTaskLaunch", payload).await?;
            match answer["threadId"].as_str() {
                Some(thread_id) => Ok(thread_id.to_owned()),
                None => Err(answer["error"].as_str().unwrap_or(UNANSWERED).to_owned()),
            }
        }
        .boxed()
    }

    fn is_non_git_project<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, String>> {
        self.folder(project_id, "nonGit").boxed()
    }

    fn send_to_thread(
        &self,
        input: ThreadManagementSendInput,
    ) -> BoxFuture<'_, Result<(), SendFailure>> {
        async move {
            if let Some(threads) = (self.local)() {
                let sent = threads.send(input);
                return self.on_server(sent, SendFailure::Failed).await;
            }
            let mut payload = json!({
                "projectId": input.project_id,
                "commandId": input.command_id,
                "threadId": input.thread_id,
                "messageId": input.message_id,
                "scheduledTaskId": input.scheduled_task_id,
                "text": input.text,
                "createdBy": input.created_by,
                "creationSource": input.creation_source,
            });
            if input.fresh_context {
                payload["freshContext"] = json!(true);
            }
            let answer = self.dispatch("scheduledTaskSend", payload).await;
            let answer = answer.map_err(SendFailure::Failed)?;
            let Some(error) = answer["error"].as_str() else {
                return Ok(());
            };
            Err(if answer["notFound"] == true {
                SendFailure::ThreadNotFound(error.to_owned())
            } else {
                SendFailure::Failed(error.to_owned())
            })
        }
        .boxed()
    }

    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, String>> {
        async move {
            let records = self
                .records(thread_id, &[], &ProjectionRecordFilter::default())
                .await?;
            Ok(records.map(|records| records.thread))
        }
        .boxed()
    }

    fn get_thread_records<'a>(
        &'a self,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, String>> {
        async move {
            self.records(thread_id, fields, &filter)
                .await?
                .ok_or_else(|| {
                    format!("No orchestration projection exists for thread {thread_id}.")
                })
        }
        .boxed()
    }

    fn get_project_thread_records<'a>(
        &'a self,
        project_id: &'a str,
        thread_id: &'a str,
        fields: &'a [ProjectionRecordField],
        filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, String>> {
        async move {
            let records = self.get_thread_records(thread_id, fields, filter).await?;
            if records.thread["projectId"] == project_id && records.thread["deletedAt"].is_null() {
                return Ok(records);
            }
            Err(format!(
                "Thread {thread_id} was not found in project {project_id}."
            ))
        }
        .boxed()
    }

    fn wait_for_thread(
        &self,
        input: ThreadManagementWaitInput,
    ) -> BoxFuture<'_, Result<Option<Value>, String>> {
        async move {
            let deadline = tokio::time::Instant::now() + Duration::from_millis(input.timeout_ms);
            loop {
                let fields = [ProjectionRecordField::Runs];
                let filter = ProjectionRecordFilter::default();
                let records = match self.records(&input.thread_id, &fields, &filter).await {
                    Ok(Some(records)) => records,
                    Ok(None) => {
                        return Err(format!(
                            "No orchestration projection exists for thread {}.",
                            input.thread_id
                        ));
                    }
                    // A busy database must not end the watch on a run.
                    Err(cause) if tokio::time::Instant::now() >= deadline => return Err(cause),
                    Err(cause) => {
                        tracing::debug!(%cause, "Could not read a scheduled run; reading again");
                        tokio::time::sleep(TICK).await;
                        continue;
                    }
                };
                let run = records
                    .runs
                    .into_iter()
                    .find(|run| run["id"].as_str() == input.run_id.as_deref());
                let settled = run.as_ref().is_none_or(|run| {
                    is_terminal_run_status(run["status"].as_str().unwrap_or_default())
                });
                if settled || tokio::time::Instant::now() >= deadline {
                    return Ok(run);
                }
                tokio::time::sleep(TICK).await;
            }
        }
        .boxed()
    }
}

impl ScheduledTaskFolders for NodeInputs {
    fn is_scratch_project<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<bool, String>> {
        self.folder(project_id, "scratch").boxed()
    }
}

impl ScheduledTaskSecrets for NodeInputs {
    fn consume<'a>(
        &'a self,
        reference: &'a str,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<String, String>> {
        async move {
            let payload = json!({ "ref": reference, "projectId": project_id });
            let answer = self
                .node
                .call("scheduledTaskConsumeSecret", payload, ANSWER);
            let answer = answer
                .await
                .map_err(|_| "The server did not answer for the secret.".to_owned())?;
            match answer["secret"].as_str() {
                Some(secret) => Ok(secret.to_owned()),
                None => Err(answer["error"].as_str().unwrap_or_default().to_owned()),
            }
        }
        .boxed()
    }
}

/// `WebhookTriggerRequest` as Node's webhook route sends it. It holds the URL token.
fn webhook_request(payload: &Value) -> Option<WebhookTriggerRequest> {
    let text = |key: &str| payload.get(key)?.as_str().map(str::to_owned);
    let headers = payload.get("headers")?.as_object()?;
    Some(WebhookTriggerRequest {
        request: WebhookRequest {
            method: text("method")?,
            path: text("path")?,
            query: text("query")?,
            headers: headers
                .iter()
                .filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())))
                .collect(),
            body_text: text("bodyText")?,
        },
        hook_id: text("hookId")?,
        token: text("token")?,
        body: base64url_decode(payload.get("body")?.as_str()?)?,
        relay_delivery_id: text("relayDeliveryId"),
        received_at: text("receivedAt"),
    })
}

fn webhook_result(result: &WebhookTriggerResult) -> Value {
    match result {
        WebhookTriggerResult::Accepted {
            delivery_id,
            outcome,
        } => json!({ "_tag": "accepted", "deliveryId": delivery_id, "outcome": outcome }),
        WebhookTriggerResult::NotReady => json!({ "_tag": "not_ready" }),
        WebhookTriggerResult::NotFound => json!({ "_tag": "not_found" }),
        WebhookTriggerResult::RejectedSignature => json!({ "_tag": "rejected_signature" }),
        WebhookTriggerResult::Disabled => json!({ "_tag": "disabled" }),
        WebhookTriggerResult::BlockedByPolicy => json!({ "_tag": "blocked_by_policy" }),
        WebhookTriggerResult::RateLimited { outcome } => {
            json!({ "_tag": "rate_limited", "outcome": outcome })
        }
        WebhookTriggerResult::Expired => json!({ "_tag": "expired" }),
    }
}

const PREFIX: &str = "internal.scheduledTasks.";
/// What Node's `ScheduledTaskService` sends here, beside `activate` and the change stream.
const METHODS: [&str; 8] = [
    "upsert",
    "setEnabled",
    "delete",
    "deleteForThread",
    "moveThreadTasks",
    "runNow",
    "rotateWebhookToken",
    "triggerWebhook",
];

async fn answer(hosted: Hosted, method: &'static str, payload: Value) -> Result<Value, Failure> {
    let invalid = || Failure::Die(json!(format!("Invalid payload for {PREFIX}{method}")));
    let string = |key: &str| {
        let value = payload.get(key).and_then(Value::as_str);
        value.map(str::to_owned).ok_or_else(invalid)
    };
    match method {
        "upsert" => {
            let input = rpc::read_upsert(&payload).ok_or_else(invalid)?;
            hosted
                .run(async move |service| rpc::upsert(&service, input).await)
                .await?
        }
        "setEnabled" => {
            let (id, enabled) = rpc::read_set_enabled(&payload).ok_or_else(invalid)?;
            hosted
                .run(async move |service| rpc::set_enabled(&service, id, enabled).await)
                .await?
        }
        "delete" => {
            let id = rpc::read_id(&payload).ok_or_else(invalid)?;
            hosted
                .run(async move |service| rpc::delete(&service, id).await)
                .await?
        }
        "rotateWebhookToken" => {
            let id = rpc::read_id(&payload).ok_or_else(invalid)?;
            hosted
                .run(async move |service| rpc::rotate_webhook_token(&service, id).await)
                .await?
        }
        "runNow" => {
            let id = rpc::read_id(&payload).ok_or_else(invalid)?;
            let ran = hosted
                .run(async move |service| service.run_now(&id).await)
                .await?
                .map_err(|error| rpc::failure(&error))?;
            let task = serde_json::to_value(&ran.task).map_err(|_| invalid())?;
            Ok(json!({ "task": task, "threadId": ran.thread_id }))
        }
        "deleteForThread" => {
            let thread_id = string("threadId")?;
            hosted
                .run(async move |service| service.delete_for_thread(&thread_id).await)
                .await?
                .map(|()| Value::Null)
                .map_err(|error| rpc::failure(&error))
        }
        "moveThreadTasks" => {
            let project_id = string("projectId")?;
            let thread_ids: Vec<String> = payload
                .get("threadIds")
                .and_then(Value::as_array)
                .ok_or_else(invalid)?
                .iter()
                .filter_map(|id| id.as_str().map(str::to_owned))
                .collect();
            hosted
                .run(async move |service| service.move_thread_tasks(&thread_ids, &project_id).await)
                .await?
                .map(|()| Value::Null)
                .map_err(|error| rpc::failure(&error))
        }
        "triggerWebhook" => {
            let request = webhook_request(&payload).ok_or_else(invalid)?;
            hosted
                .run(async move |service| service.trigger_webhook(request).await)
                .await?
                .map(|result| webhook_result(&result))
                .map_err(|error| rpc::failure(&error))
        }
        _ => Err(invalid()),
    }
}

/// The change stream Node reads its own list after.
fn changes() -> BoxStream<'static, Result<Vec<Value>, Failure>> {
    match SCHEDULED_TASKS.get() {
        Some(hosted) => hosted
            .service
            .changes()
            .map(|()| Ok(vec![Value::Null]))
            .boxed(),
        None => stream::once(future::ready(Err(not_active()))).boxed(),
    }
}

fn not_active() -> Failure {
    Failure::Die(json!("Scheduled tasks are not active in ortresd"))
}

/// The `internal.scheduledTasks.*` requests of Node.
pub fn routes(router: Router, tables: &Arc<OwnedTables>, node: &Arc<NodeCalls>) -> Router {
    let (tables, node) = (Arc::clone(tables), Arc::clone(node));
    let router = router
        .unary(&format!("{PREFIX}activate"), move |payload, _| {
            let (tables, node) = (Arc::clone(&tables), Arc::clone(&node));
            async move {
                let local: FindLocalThreads = Arc::new(run::local_threads);
                SCHEDULED_TASKS
                    .activate(&tables, node, local, &payload["policy"])
                    .await
                    .map(|()| Value::Null)
            }
            .boxed()
        })
        .stream(&format!("{PREFIX}streamChanges"), |_, _| changes());
    METHODS.iter().fold(router, |router, method| {
        router.unary(&format!("{PREFIX}{method}"), move |payload, _| {
            async move {
                let hosted = SCHEDULED_TASKS.get().ok_or_else(not_active)?;
                answer(hosted, method, payload).await
            }
            .boxed()
        })
    })
}

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
