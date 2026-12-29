//! `orchestrationDispatch` over the threads of this process (OrtresdDispatch.ts).

use std::sync::Arc;

use futures::future::{BoxFuture, FutureExt as _};
use ortres_orchestration::orchestrator::{OrchestratorError, OrchestratorV2DispatchResult};
use ortres_orchestration::thread_management_service::ThreadManagementFailure;
use ortres_protocol::message::error_defect;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::link_created_pull_request::{
    CreatedPullRequest, CreatedPullRequestServices, PullRequestThreads, link_created_pull_request,
};
use crate::nested_defect::caused_by;
use crate::orchestrator_runtime::run::RunningThreads;
use crate::project::project_service::{
    ProjectCreateInput, ProjectService, ProjectServiceError, ProjectUpdateInput,
};
use crate::project::project_setup_script_runner::ProjectSetupScriptRunnerInput;
use crate::pull_request::pull_request_service::live::PullRequestLive;
use crate::pull_request::pull_request_service::live::refreshes::REFRESHES;
use crate::pull_request::pull_request_service::pull_request_merge_event::ProjectShells;
use crate::refresh_pushed_pull_requests::{
    PushedFrom, PushedPullRequestServices, PushedPullRequests, PushedThreads,
    refresh_pushed_pull_requests,
};

/// Why an op was not done.
enum Stopped {
    /// `{ error }`, which the caller words for its own client.
    Refused(Value),
    /// A defect.
    Died(String),
}

type Done = Result<Value, Stopped>;

/// `OrtresdDispatch`'s projects.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewProject {
    command_id: String,
    project_id: String,
    title: String,
    workspace_root: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetupScript {
    thread_id: String,
    project_cwd: String,
    worktree_path: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FinishedAction {
    cwd: String,
    thread_id: Option<String>,
    project_id: Option<String>,
    result: Value,
}

/// Without what was sent: it can hold what a user wrote.
fn read<'de, Input: Deserialize<'de>>(input: &'de Value) -> Result<Input, Stopped> {
    Input::deserialize(input)
        .map_err(|_| Stopped::Died("Invalid input for a command of the threads".to_owned()))
}

fn refused(message: &str, defect: Value) -> Stopped {
    Stopped::Refused(json!({ "message": message, "defect": defect }))
}

fn project_refusal(error: &ProjectServiceError) -> Stopped {
    let mut refusal = json!({ "message": error.message(), "defect": error.to_defect() });
    if let ProjectServiceError::Conflict(conflict) = error {
        refusal["conflictingProjectId"] = json!(conflict.conflicting_project_id);
    }
    Stopped::Refused(refusal)
}

/// `value` is the error as its schema encodes it: without its message, and with a cause that is a
/// defect already or the text that Node gave as one.
fn encoded(value: &Value, message: &str) -> Value {
    let name = value["_tag"].as_str().unwrap_or("Error");
    match value.get("cause").filter(|cause| !cause.is_null()) {
        Some(cause) => caused_by(name, message, cause.clone()),
        None => error_defect(name, message),
    }
}

fn thread_refusal(error: &ThreadManagementFailure) -> Stopped {
    let message = error.to_string();
    match error.to_value() {
        Some(value) => refused(&message, encoded(&value, &message)),
        None => Stopped::Died(message),
    }
}

fn orchestrator_refusal(error: &OrchestratorError) -> Stopped {
    let message = error.to_string();
    refused(&message, encoded(&error.to_value(), &message))
}

fn new_project(input: &Value) -> Result<ProjectCreateInput, Stopped> {
    let project: NewProject = read(input)?;
    Ok(ProjectCreateInput {
        command_id: project.command_id,
        project_id: project.project_id,
        title: project.title,
        workspace_root: project.workspace_root,
        ..ProjectCreateInput::default()
    })
}

fn project_update(input: &Value) -> Result<ProjectUpdateInput, Stopped> {
    let text = |name: &str| input[name].as_str().map(str::to_owned);
    let ids = text("commandId").zip(text("projectId"));
    let (command_id, project_id) =
        ids.ok_or_else(|| Stopped::Died("Invalid input for a change of a project".to_owned()))?;
    let icon = input.get("projectIcon").map(read).transpose()?;
    Ok(ProjectUpdateInput {
        command_id,
        project_id,
        project_icon: icon.map(Some),
        ..ProjectUpdateInput::default()
    })
}

const ADOPT: &str = "thread.project.adopt-folder";
const SHARE: &str = "thread.guest-share.open";

/// The command of `kind` with the members of `input`.
fn command(kind: &str, input: &Value) -> Value {
    let mut command = input.clone();
    command["type"] = json!(kind);
    command
}

type Dispatched<Error> = Result<OrchestratorV2DispatchResult, Error>;

fn sent(dispatched: Dispatched<ThreadManagementFailure>) -> Done {
    let dispatched = dispatched.map_err(|error| thread_refusal(&error))?;
    Ok(json!({ "sequence": dispatched.sequence }))
}

fn shared(dispatched: Dispatched<OrchestratorError>) -> Done {
    let dispatched = dispatched.map_err(|error| orchestrator_refusal(&error))?;
    Ok(json!({ "sequence": dispatched.sequence }))
}

async fn dispatch_to_threads(threads: &RunningThreads, command: &Value) -> Done {
    sent(threads.runtime.threads.management().dispatch(command).await)
}

async fn change_project(projects: &ProjectService, op: &str, input: &Value) -> Done {
    match op {
        "projectCreate" => {
            let created = projects.create(new_project(input)?).await;
            let project = created.map_err(|error| project_refusal(&error))?;
            Ok(json!({ "projectId": project.id }))
        }
        "projectBootstrap" => {
            let made = projects.bootstrap(new_project(input)?).await;
            let made = made.map_err(|error| project_refusal(&error))?;
            Ok(json!({ "projectId": made.project.id, "created": made.created }))
        }
        _ => {
            let updated = projects.update(project_update(input)?).await;
            let updated = updated.map_err(|error| project_refusal(&error));
            updated.map(|_| Value::Null)
        }
    }
}

/// The threads as what follows a Git action reads them.
struct Threads<'a>(&'a RunningThreads);

impl PushedThreads for Threads<'_> {
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, Value>> {
        async move {
            let shell = self.0.runtime.orchestrator.get_thread_shell(thread_id);
            shell.await.map_err(|error| error.to_value())
        }
        .boxed()
    }
}

impl PullRequestThreads for Threads<'_> {
    fn dispatch(&self, command: Value) -> BoxFuture<'_, Result<(), Value>> {
        async move {
            let dispatched = self.0.runtime.orchestrator.dispatch(&command).await;
            dispatched.map(drop).map_err(|error| error.to_value())
        }
        .boxed()
    }
}

struct Projects(Arc<ProjectService>);

impl ProjectShells for Projects {
    fn list_shells(
        &self,
        project_ids: Option<Vec<String>>,
    ) -> BoxFuture<'static, Result<Vec<Value>, Value>> {
        let projects = Arc::clone(&self.0);
        async move {
            let shells = projects.list_shells(project_ids.as_deref()).await;
            shells.map_err(|error| error.to_value())
        }
        .boxed()
    }

    fn get_shell(&self, project_id: String) -> BoxFuture<'static, Result<Option<Value>, Value>> {
        let projects = Arc::clone(&self.0);
        async move {
            let shell = projects.get_shell(&project_id).await;
            shell.map_err(|error| error.to_value())
        }
        .boxed()
    }
}

struct PullRequests<'a>(&'a PullRequestLive);

impl PushedPullRequests for PullRequests<'_> {
    fn refresh_after_turn<'a>(&'a self, project_id: &'a str, pushed: bool) -> BoxFuture<'a, ()> {
        async move {
            self.0.refresh_after_turn(project_id, pushed).await;
            // The clients follow these revisions, not those of the service.
            REFRESHES.raise_unreported();
        }
        .boxed()
    }
}

/// What ws.ts does once a Git action succeeded. Neither part fails.
async fn stacked_action_finished(threads: &RunningThreads, input: &Value) -> Done {
    let finished: FinishedAction = read(input)?;
    let projects = Projects(Arc::clone(&threads.projects));
    let source_control = threads.source_control();
    if let Some(thread_id) = &finished.thread_id {
        let services = CreatedPullRequestServices {
            threads: &Threads(threads),
            projects: &projects,
            identities: &*source_control.repository_identities,
            definitions: &source_control.definitions,
        };
        let created = CreatedPullRequest {
            thread_id,
            cwd: &finished.cwd,
            pr: &finished.result["pr"],
        };
        let command_id = || format!("server:pr-created-link:{}", uuid::Uuid::new_v4());
        link_created_pull_request(services, created, command_id).await;
    }
    let services = PushedPullRequestServices {
        threads: &Threads(threads),
        projects: &projects,
        pull_requests: &PullRequests(threads.pull_requests()),
    };
    let from = PushedFrom {
        cwd: &finished.cwd,
        thread_id: finished.thread_id.as_deref(),
        project_id: finished.project_id.as_deref(),
    };
    let pushed = finished.result["push"]["status"].as_str();
    refresh_pushed_pull_requests(services, from, pushed.unwrap_or_default()).await;
    Ok(Value::Null)
}

/// The commands of [`run`].
const OPS: [&str; 10] = [
    "ready",
    "projectSetupScript",
    "projectCreate",
    "projectBootstrap",
    "projectUpdate",
    "adoptFolder",
    "linkRequestRecord",
    "guestShareOpen",
    "connectHostname",
    "stackedActionFinished",
];

/// The scheduled tasks are not among them: they reach the threads of this process themselves.
pub fn is_dispatched(payload: &Value) -> bool {
    payload["op"].as_str().is_some_and(|op| OPS.contains(&op))
}

async fn run(threads: &RunningThreads, op: &str, input: &Value) -> Done {
    match op {
        "ready" => Ok(Value::Null),
        "projectSetupScript" => {
            let script: SetupScript = read(input)?;
            let ran = threads
                .setup_script_runner()
                .run_for_thread(ProjectSetupScriptRunnerInput {
                    thread_id: script.thread_id,
                    project_cwd: Some(script.project_cwd),
                    worktree_path: script.worktree_path,
                    ..ProjectSetupScriptRunnerInput::default()
                });
            let ran = ran.await.map_err(|error| {
                let message = error.message();
                refused(&message, error_defect(error.tag(), &message))
            });
            ran.map(|_| Value::Null)
        }
        "projectCreate" | "projectBootstrap" | "projectUpdate" => {
            change_project(&threads.projects, op, input).await
        }
        "adoptFolder" => dispatch_to_threads(threads, &command(ADOPT, input)).await,
        "linkRequestRecord" => dispatch_to_threads(threads, input).await,
        "guestShareOpen" => {
            let command = command(SHARE, input);
            shared(threads.runtime.orchestrator.dispatch(&command).await)
        }
        "connectHostname" => {
            let facts = match crate::auth::owner::connect() {
                Some(connect) => connect.inspect_connector().await,
                None => None,
            };
            Ok(json!(facts.and_then(|facts| facts.hostname)))
        }
        "stackedActionFinished" => stacked_action_finished(threads, input).await,
        _ => Err(Stopped::Died(format!(
            "This server does not dispatch {op} without Node"
        ))),
    }
}

/// `Err` is a defect.
pub async fn dispatch(threads: &RunningThreads, payload: &Value) -> Result<Value, String> {
    let op = payload["op"].as_str().unwrap_or_default();
    answered(run(threads, op, &payload["input"]).await)
}

fn answered(done: Done) -> Result<Value, String> {
    match done {
        Ok(value) => Ok(json!({ "ok": value })),
        Err(Stopped::Refused(error)) => Ok(json!({ "error": error })),
        Err(Stopped::Died(message)) => Err(message),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::guest_share_service::tests::world::World;
    use crate::project::project_service::test_fixture::Fixture;

    fn died<T>(read: Result<T, Stopped>) -> bool {
        matches!(read, Err(Stopped::Died(_)))
    }

    #[test]
    fn reads_the_commands_as_node_does() {
        let input =
            json!({ "commandId": "c", "projectId": "p", "title": "T", "workspaceRoot": "/w" });
        let project = new_project(&input).ok().unwrap();
        assert_eq!(project.command_id, "c");
        assert_eq!(project.workspace_root, "/w");
        assert_eq!(project.create_workspace_root_if_missing, None);
        assert!(died(new_project(&json!({ "commandId": "c" }))));

        let icon = json!({ "kind": "emoji", "emoji": "x" });
        let input = json!({ "commandId": "c", "projectId": "p", "projectIcon": icon });
        let update = project_update(&input).ok().unwrap();
        assert_eq!(json!(update.project_icon), icon);
        let input = json!({ "commandId": "c", "projectId": "p" });
        assert_eq!(project_update(&input).ok().unwrap().project_icon, None);
        assert!(died(project_update(&json!({ "projectId": "p" }))));

        let adopt = command("thread.project.adopt-folder", &json!({ "threadId": "t" }));
        assert_eq!(
            adopt,
            json!({ "type": "thread.project.adopt-folder", "threadId": "t" })
        );
    }

    #[test]
    fn an_error_becomes_the_defect_that_node_sends() {
        let value = json!({ "_tag": "OrchestratorCommandRejectedError", "commandId": "c" });
        assert_eq!(
            encoded(&value, "No such thread"),
            json!({ "name": "OrchestratorCommandRejectedError", "message": "No such thread" })
        );
    }

    fn golden() -> Value {
        serde_json::from_str(include_str!(
            "../../../../fixtures/golden/thread_dispatch/node.json"
        ))
        .unwrap()
    }

    /// Node answers a defect with nothing.
    fn check(step: &Value, done: Done) {
        let answer = answered(done).ok();
        assert_eq!(answer.as_ref(), step.get("answer"), "{}", step["name"]);
    }

    #[tokio::test]
    async fn changes_projects_as_node_does() {
        let projects = Fixture::new().service();
        for step in golden()["projects"].as_array().unwrap() {
            let payload = &step["payload"];
            let op = payload["op"].as_str().unwrap();
            assert!(is_dispatched(payload));
            check(step, change_project(&projects, op, &payload["input"]).await);
        }
    }

    #[tokio::test]
    async fn sends_commands_to_threads_as_node_does() {
        let golden = golden();
        let world = World::new().await;
        world
            .orchestrator
            .dispatch(&golden["thread"])
            .await
            .unwrap();
        for step in golden["threads"].as_array().unwrap() {
            let payload = &step["payload"];
            let input = &payload["input"];
            assert!(is_dispatched(payload));
            let command = match payload["op"].as_str().unwrap() {
                "adoptFolder" => command(ADOPT, input),
                "guestShareOpen" => command(SHARE, input),
                _ => input.clone(),
            };
            let dispatched = world.orchestrator.dispatch(&command).await;
            let done = if payload["op"] == "guestShareOpen" {
                shared(dispatched)
            } else {
                sent(dispatched.map_err(ThreadManagementFailure::from))
            };
            check(step, done);
        }
    }
}
