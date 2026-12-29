//! What clients ask of the threads that ortresd runs (`apps/server/src/ws.ts`). While Node runs
//! them, and for what [`is_here`] refuses, the request goes on to Node.
//!
//! Once a write began here it is never handed back to Node, which would run it a second time.
//! Every launch runs here, also one that Node takes from a client or starts itself
//! (`node_launches.rs`), so the setups that a client follows and cancels are all here.

use std::sync::Arc;

use futures::stream::BoxStream;
use futures::{FutureExt as _, StreamExt as _, stream};
use ortres_orchestration::command_output_hub::CommandOutputTarget;
use ortres_orchestration::provider_session_manager::ProviderSessionManagerV2Shape as _;
use ortres_orchestration::runtime_layer::{
    ClientCommandError, ProjectIdentity, ShellProjects, ShellSubscription, ThreadSubscription,
    dispatch_for_client, is_client_command, is_client_launch, is_preparation_retry,
    launch_for_client, launches_with_sign_out_prompt, refused_agent_profile, retry_for_client,
    sends_provider_sign_out_prompt,
};
use ortres_protocol::server::{ChunkStream, UnaryResult};
use ortres_protocol::{Failure, Router};
use serde_json::{Value, json};

use super::run::{self, RunningThreads};
use crate::methods::{is_untrimmed, missing_scope, require_scope};
use crate::orchestration_subscribe_prompt_suggestion as prompt_suggestion;
use crate::orchestration_thread_stop::{self as thread_stop, read_force_stop, read_stop_workflow};
use crate::project::project_enrichment_service::{ProjectEnrichment, ProjectEnrichmentService};
use crate::rpc_scopes::required_scope;

const DISPATCH_COMMAND: &str = "orchestration.dispatchCommand";
const LAUNCH_THREAD: &str = "orchestration.launchThread";
const FORCE_STOP_THREAD: &str = "orchestration.forceStopThread";
const STOP_WORKFLOW: &str = "orchestration.stopWorkflow";
const WORKTREE_SETUP_CANCEL: &str = "worktreeSetup.cancel";
const SUBSCRIBE_WORKTREE_SETUP: &str = "subscribeWorktreeSetup";
const SUBSCRIBE_SHELL: &str = "orchestration.subscribeShell";
const SUBSCRIBE_THREAD: &str = "orchestration.subscribeThread";
const SUBSCRIBE_COMMAND_OUTPUT: &str = "orchestration.subscribeCommandOutput";
const SUBSCRIBE_PROMPT_SUGGESTION: &str = "orchestration.subscribePromptSuggestion";

const MANAGE_PROVIDERS: &str = "providers:manage";

const UNARY: [&str; 5] = [
    DISPATCH_COMMAND,
    LAUNCH_THREAD,
    FORCE_STOP_THREAD,
    STOP_WORKFLOW,
    WORKTREE_SETUP_CANCEL,
];
const STREAMS: [&str; 5] = [
    SUBSCRIBE_WORKTREE_SETUP,
    SUBSCRIBE_SHELL,
    SUBSCRIBE_THREAD,
    SUBSCRIBE_COMMAND_OUTPUT,
    SUBSCRIBE_PROMPT_SUGGESTION,
];

pub fn is_client_method(tag: &str) -> bool {
    UNARY.contains(&tag) || STREAMS.contains(&tag)
}

fn id(payload: &Value, key: &str) -> Option<String> {
    let id = payload.get(key)?.as_str()?;
    (!id.is_empty() && is_untrimmed(id)).then(|| id.to_owned())
}

fn command_output_target(payload: &Value) -> Option<CommandOutputTarget> {
    Some(CommandOutputTarget {
        thread_id: id(payload, "threadId")?,
        item_id: id(payload, "itemId")?,
    })
}

/// Whether Node's schema would take this payload and leave it as it is.
fn is_valid_input(tag: &str, payload: &Value) -> bool {
    match tag {
        DISPATCH_COMMAND => is_client_command(payload),
        LAUNCH_THREAD => is_client_launch(payload),
        WORKTREE_SETUP_CANCEL | SUBSCRIBE_WORKTREE_SETUP => id(payload, "threadId").is_some(),
        FORCE_STOP_THREAD => read_force_stop(payload).is_some(),
        STOP_WORKFLOW => read_stop_workflow(payload).is_some(),
        SUBSCRIBE_SHELL => ShellSubscription::read(payload).is_some(),
        SUBSCRIBE_THREAD => ThreadSubscription::read(payload).is_some(),
        SUBSCRIBE_COMMAND_OUTPUT => command_output_target(payload).is_some(),
        SUBSCRIBE_PROMPT_SUGGESTION => prompt_suggestion::is_valid_input(payload),
        _ => false,
    }
}

/// Asked for each request: Node can leave the threads to ortresd while a client is connected.
pub fn is_here(tag: &str, payload: &Value) -> bool {
    let Ok(threads) = run::running() else {
        return false;
    };
    is_valid_input(tag, payload)
        && (!matches!(tag, DISPATCH_COMMAND | LAUNCH_THREAD) || threads.files.has_texts(payload))
}

/// `requiredScopesForRpcCall`.
fn authorize(scopes: &[String], tag: &str, payload: &Value) -> Result<(), Failure> {
    let scope = required_scope(tag).ok_or_else(|| invalid(tag))?;
    require_scope(scopes, scope)?;
    let signs_out = match tag {
        DISPATCH_COMMAND => sends_provider_sign_out_prompt(payload),
        LAUNCH_THREAD => launches_with_sign_out_prompt(payload),
        _ => false,
    };
    if signs_out {
        require_scope(scopes, MANAGE_PROVIDERS)?;
    }
    Ok(())
}

fn invalid(tag: &str) -> Failure {
    Failure::Die(json!(format!("Invalid input for {tag}")))
}

fn running() -> Result<Arc<RunningThreads>, Failure> {
    run::running().map_err(|error| Failure::Die(json!(error)))
}

fn refused(error: ClientCommandError) -> Failure {
    match error {
        ClientCommandError::Refused(error) => Failure::Fail(error),
        ClientCommandError::MissingScope(scope) => missing_scope(scope),
        ClientCommandError::Defect(message) => Failure::Die(json!(message)),
    }
}

async fn answer(
    threads: &RunningThreads,
    tag: &str,
    payload: Value,
    manages_providers: bool,
) -> Result<Value, Failure> {
    let runtime = &threads.runtime;
    let intake = &threads.files.intake;
    let launches = &threads.launches.launches;
    match tag {
        DISPATCH_COMMAND if is_preparation_retry(&payload) => {
            let retried = retry_for_client(launches, payload).await;
            retried.map_err(refused)
        }
        DISPATCH_COMMAND => {
            if payload["type"] == "thread.metadata.update"
                && let Some(profile_id) = payload.get("agentProfileId").and_then(Value::as_str)
            {
                let profiles = &threads.tools.agent_profiles;
                match profiles.require_launchable(profile_id).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) => {
                        return Err(refused(refused_agent_profile(
                            &payload,
                            &error.to_string(),
                        )));
                    }
                    Err(error) => {
                        let cause = json!({
                            "name": "AgentProfileError",
                            "message": error.to_string(),
                        });
                        return Err(Failure::Fail(json!({
                            "_tag": "OrchestrationV2DispatchCommandError",
                            "commandId": payload["commandId"],
                            "commandType": payload["type"],
                            "message": error.to_string(),
                            "cause": cause,
                        })));
                    }
                }
            }
            let dispatched = dispatch_for_client(intake, payload, manages_providers).await;
            dispatched.map_err(refused)
        }
        LAUNCH_THREAD => {
            if let Some(profile_id) = payload.get("agentProfileId").and_then(Value::as_str) {
                let profiles = &threads.tools.agent_profiles;
                match profiles.require_launchable(profile_id).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) => {
                        let message = error.to_string();
                        return Err(Failure::Fail(json!({
                            "_tag": "OrchestrationV2ThreadLaunchError",
                            "commandId": payload["commandId"],
                            "projectId": payload["projectId"],
                            "message": message,
                            "cause": {
                                "name": "AgentProfileNotLaunchableError",
                                "message": message,
                            },
                        })));
                    }
                    Err(error) => {
                        let message = error.to_string();
                        return Err(Failure::Fail(json!({
                            "_tag": "OrchestrationV2ThreadLaunchError",
                            "commandId": payload["commandId"],
                            "projectId": payload["projectId"],
                            "message": message,
                            "cause": {
                                "name": "AgentProfileError",
                                "message": message,
                            },
                        })));
                    }
                }
            }
            let launched = launch_for_client(intake, launches, payload).await;
            launched.map_err(refused)
        }
        WORKTREE_SETUP_CANCEL => {
            let thread_id = id(&payload, "threadId").ok_or_else(|| invalid(tag))?;
            let cancelled = threads.launches.setups.cancel(&thread_id).await;
            Ok(json!({ "cancelled": cancelled }))
        }
        FORCE_STOP_THREAD => {
            let input = read_force_stop(&payload).ok_or_else(|| invalid(tag))?;
            thread_stop::force_stop_thread(&*runtime.threads, input).await
        }
        STOP_WORKFLOW => {
            let input = read_stop_workflow(&payload).ok_or_else(|| invalid(tag))?;
            thread_stop::stop_workflow(&*runtime.threads, input).await
        }
        _ => Err(invalid(tag)),
    }
}

struct Projects(Arc<ProjectEnrichmentService>);

fn identity(workspace_root: String, enrichment: ProjectEnrichment) -> ProjectIdentity {
    ProjectIdentity {
        workspace_root,
        identity: json!(enrichment.repository_identity),
        resolved: enrichment.repository_identity_resolved,
    }
}

impl ShellProjects for Projects {
    fn available(&self, workspace_root: &str) -> ProjectIdentity {
        identity(
            workspace_root.to_owned(),
            self.0.get_available(workspace_root),
        )
    }

    fn changes(&self) -> BoxStream<'static, ProjectIdentity> {
        let changes = self.0.subscribe_changes();
        let changes = stream::unfold(changes, |mut changes| async move {
            let change = changes.take().await?;
            let resolved = change.repository_identity_resolved;
            let mut identity = identity(change.workspace_root, change.enrichment);
            identity.resolved = resolved;
            Some((identity, changes))
        });
        changes.boxed()
    }
}

/// `orchestration.getThreadProjection` for a thread that `thread_projection_rpcs` leaves to Node.
pub async fn thread_projection(thread_id: &str) -> Result<Value, Failure> {
    let threads = running()?;
    let projection = threads.runtime.thread_projection(thread_id).await;
    projection.map_err(Failure::Fail)
}

/// `orchestration.getTurnItem` for any item, which needs the threads to run here: a thread of the
/// first version is imported by it.
pub async fn turn_item(thread_id: &str, item_id: &str) -> Result<Value, Failure> {
    let threads = running()?;
    let item = threads.runtime.turn_item(thread_id, item_id).await;
    item.map_err(Failure::Fail)
}

/// `GET /api/orchestration/shell`.
pub async fn shell_snapshot(
    threads: &RunningThreads,
    input: ShellSubscription,
) -> Result<Value, Value> {
    let projects = Arc::new(Projects(Arc::clone(&threads.project_enrichment)));
    threads.runtime.shell_snapshot(input, projects).await
}

fn follow(threads: &RunningThreads, tag: &str, payload: &Value) -> Option<ChunkStream> {
    let runtime = &threads.runtime;
    match tag {
        SUBSCRIBE_SHELL => {
            let projects = Arc::new(Projects(Arc::clone(&threads.project_enrichment)));
            let items = runtime.subscribe_shell(ShellSubscription::read(payload)?, projects);
            Some(items.map(|items| items.map_err(Failure::Fail)).boxed())
        }
        SUBSCRIBE_WORKTREE_SETUP => Some(threads.launches.follow_setup(&id(payload, "threadId")?)),
        SUBSCRIBE_THREAD => {
            let items = runtime.subscribe_thread(ThreadSubscription::read(payload)?);
            Some(items.map(|items| items.map_err(Failure::Fail)).boxed())
        }
        SUBSCRIBE_COMMAND_OUTPUT => {
            let target = command_output_target(payload)?;
            let frames = runtime.stores.command_output.subscribe(target);
            let frames = frames.map(|frame| match frame {
                Ok(frame) => Ok(vec![json!(frame)]),
                Err(error) => Err(Failure::Fail(json!(error))),
            });
            Some(frames.boxed())
        }
        SUBSCRIBE_PROMPT_SUGGESTION => prompt_suggestion::subscribe(payload, |thread_id| {
            runtime
                .provider_sessions
                .subscribe_prompt_suggestion(thread_id)
        }),
        _ => None,
    }
}

fn unary(scopes: Arc<Vec<String>>, tag: &'static str, payload: Value) -> UnaryResult {
    async move {
        authorize(&scopes, tag, &payload)?;
        let threads = running()?;
        // Its own task: a write that began goes on to its end when the client goes away.
        let manages_providers = scopes.iter().any(|scope| scope == MANAGE_PROVIDERS);
        let answered = async move { answer(&threads, tag, payload, manages_providers).await };
        let answered = tokio::spawn(answered);
        let failed = |error: tokio::task::JoinError| Failure::Die(json!(error.to_string()));
        answered.await.map_err(failed)?
    }
    .boxed()
}

fn open(scopes: &[String], tag: &str, payload: &Value) -> Result<ChunkStream, Failure> {
    authorize(scopes, tag, payload)?;
    let threads = running()?;
    follow(&threads, tag, payload).ok_or_else(|| invalid(tag))
}

pub fn routes(mut router: Router, scopes: &Arc<Vec<String>>) -> Router {
    for tag in UNARY {
        let scopes = Arc::clone(scopes);
        router = router.unary(tag, move |payload, _| {
            unary(Arc::clone(&scopes), tag, payload)
        });
    }
    for tag in STREAMS {
        let scopes = Arc::clone(scopes);
        router = router.stream(tag, move |payload, _| match open(&scopes, tag, &payload) {
            Ok(chunks) => chunks,
            Err(failure) => stream::once(async move { Err(failure) }).boxed(),
        });
    }
    router
}

#[cfg(test)]
#[path = "client_methods_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
