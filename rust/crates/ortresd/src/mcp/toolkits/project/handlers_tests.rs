//! The cases of `apps/server/src/mcp/toolkits/project/handlers.test.ts`, over fakes of the
//! services.

use std::collections::HashSet;
use std::process::Command;
use std::sync::{Arc, Mutex};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_orchestration::orchestrator::{
    CeilingRefusal, OrchestratorError, OrchestratorV2DispatchResult,
};
use ortres_orchestration::thread_launch_service::{CheckWorktreeBaseInput, WorktreeBaseError};
use ortres_orchestration::thread_management_service::{
    ProjectThread, ThreadManagementError, ThreadManagementFailure, ThreadManagementWaitInput,
    ThreadManagementWaitResult,
};
use ortres_orchestration::thread_message_intake::{
    ThreadLaunchFailure, ThreadLaunchResult, ThreadMessageIntakeError,
};
use ortres_shared::server_settings::{ServerProvider, ServerSettings};
use ortres_store::thread_records::records::ThreadRecords;
use ortres_store::thread_records::{ProjectionRecordField, ProjectionRecordFilter};
use pretty_assertions::assert_eq;
use serde_json::{Map, Value, json};

use super::{Ports, Tool, answer};
use crate::agent_profiles::agent_profile_service::{
    AgentProfileFields, AgentProfileFile, AgentProfileSnapshot, StoredAgentProfile,
};
use crate::auth::pairing_grant_store::AuthMcpClientAccess;
use crate::git_execute::{GitResult, GitRun, execute_git};
use crate::mcp::mcp_invocation_context::{
    McpCapability, McpClientCaller, McpInvocationScope, McpThreadCaller,
};
use crate::mcp::thread_access::ThreadAccessReads;
use crate::mcp::tool_handler::ToolOutcome;
use crate::mcp::toolkits::project::ports::{ProjectPorts, list_worktree_paths};
use crate::project::managed_project_folders::NamedProject;
use crate::project::project_service::{
    Project, ProjectCreateInput, ProjectDeleteInput, ProjectInvalidError, ProjectPage,
    ProjectServiceError, ProjectUpdateInput,
};
use crate::server_settings_codec::default_server_settings;
use crate::source_control::source_control_repository_service::{
    CloneInput, CloneOptions, CloneRepositoryResult,
};

const PROJECT: &str = "project:client-target";

type BaseCheck =
    Box<dyn Fn(&CheckWorktreeBaseInput) -> Result<(), WorktreeBaseError> + Send + Sync>;

struct Fake {
    settings: Value,
    workspace_root: String,
    /// The project's own default model, which a test can clear between launches.
    default_model: Mutex<Option<Value>>,
    providers: Vec<Value>,
    scanned: Option<Vec<ServerProvider>>,
    profiles: Vec<(&'static str, &'static str, Option<&'static str>)>,
    check_base: Option<BaseCheck>,
    refused_by_ceiling: bool,
    unreadable: bool,
    refused_update: Option<&'static str>,
    scratch: bool,
    launched: Mutex<Vec<Value>>,
    deleted: Mutex<Vec<String>>,
    discarded: Mutex<Vec<String>>,
    created: Mutex<Vec<ProjectCreateInput>>,
    cloned: Mutex<Vec<(CloneInput, bool)>>,
    caller_shell: Mutex<Option<Value>>,
    wait_result: Mutex<Option<ThreadManagementWaitResult>>,
    dispatched: Mutex<Vec<Value>>,
    launch_run: bool,
}

fn model() -> Value {
    json!({ "instanceId": "claudeAgent", "model": "claude-opus" })
}

fn settings() -> Value {
    let mut settings = default_server_settings().clone();
    settings["fallbackModelSelection"] = Value::Null;
    settings["newWorktreesStartFromOrigin"] = json!(false);
    settings["defaultThreadEnvMode"] = Value::Null;
    // Every provider is off until someone turns it on, and a default model needs its provider.
    settings["providerInstances"] = json!({
        "claudeAgent": { "driver": "claudeAgent", "enabled": true },
        "codex": { "driver": "codex", "enabled": true },
    });
    settings
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            settings: settings(),
            workspace_root: "/projects/client-target".to_owned(),
            default_model: Mutex::new(Some(model())),
            scanned: None,
            providers: Vec::new(),
            profiles: Vec::new(),
            check_base: None,
            refused_by_ceiling: false,
            unreadable: false,
            refused_update: None,
            scratch: false,
            launched: Mutex::default(),
            deleted: Mutex::default(),
            discarded: Mutex::default(),
            created: Mutex::default(),
            cloned: Mutex::default(),
            caller_shell: Mutex::default(),
            wait_result: Mutex::default(),
            dispatched: Mutex::default(),
            launch_run: false,
        }
    }
}

impl Fake {
    fn with(mut self, key: &str, value: Value) -> Self {
        self.settings[key] = value;
        self
    }

    fn read<T>(&self, value: T) -> Result<T, ProjectServiceError> {
        if self.unreadable {
            return Err(ProjectServiceError::Invalid(ProjectInvalidError {
                project_id: PROJECT.to_owned(),
                detail: "The database cannot be read.".to_owned(),
            }));
        }
        Ok(value)
    }

    fn project(&self, id: &str) -> Project {
        Project {
            id: id.to_owned(),
            title: "Client target".to_owned(),
            workspace_root: self.workspace_root.clone(),
            repository_identity: None,
            favicon_path: None,
            default_model_selection: self.default_model.lock().unwrap().clone(),
            default_thread_env_mode: None,
            auto_pull: false,
            project_icon: None,
            scripts: serde_json::from_value(json!([{
                "id": "stale", "name": "Stale", "command": "true", "icon": "play",
                "runOnWorktreeCreate": false,
            }]))
            .unwrap(),
            tracked_folders: Vec::new(),
            pinned_at: None,
            archived_at: None,
            created_at: "2026-01-01T00:00:00.000Z".to_owned(),
            updated_at: "2026-01-01T00:00:00.000Z".to_owned(),
            deleted_at: None,
        }
    }

    fn launched(&self) -> Vec<Value> {
        self.launched.lock().unwrap().clone()
    }
}

impl ThreadAccessReads for Fake {
    fn get_thread_shell<'a>(
        &'a self,
        thread_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Value>, OrchestratorError>> {
        // A thread exists once a launch started it.
        let caller = self
            .caller_shell
            .lock()
            .unwrap()
            .clone()
            .filter(|shell| shell["id"].as_str() == Some(thread_id));
        let shell = caller.or_else(|| {
            self.launched()
                .into_iter()
                .find(|launch| launch["threadId"] == thread_id)
                .map(|launch| {
                    json!({
                        "id": launch["threadId"],
                        "projectId": launch["projectId"],
                        "modelSelection": launch["modelSelection"],
                        "deletedAt": null,
                    })
                })
        });
        async move { Ok(shell) }.boxed()
    }

    fn get_project_thread_records<'a>(
        &'a self,
        _input: ProjectThread<'a>,
        _fields: &'a [ProjectionRecordField],
        _filter: ProjectionRecordFilter,
    ) -> BoxFuture<'a, Result<ThreadRecords, ThreadManagementError>> {
        unreachable!("no project tool reads thread records")
    }
}

fn ready<'a, T: Send + 'a>(value: T) -> BoxFuture<'a, T> {
    async move { value }.boxed()
}

impl ProjectPorts for Fake {
    fn get_settings(&self) -> BoxFuture<'_, Option<ServerSettings>> {
        ready(self.settings.as_object().cloned())
    }

    fn list_page(
        &self,
        _cursor: usize,
        _limit: usize,
    ) -> BoxFuture<'_, Result<ProjectPage, ProjectServiceError>> {
        ready(self.read(ProjectPage {
            projects: vec![self.project(PROJECT)],
            next_cursor: None,
        }))
    }

    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, Result<Option<Project>, ProjectServiceError>> {
        ready(self.read((project_id == PROJECT).then(|| self.project(project_id))))
    }

    fn create(
        &self,
        input: ProjectCreateInput,
    ) -> BoxFuture<'_, Result<Project, ProjectServiceError>> {
        let project = self.project(&input.project_id);
        self.created.lock().unwrap().push(input);
        ready(Ok(project))
    }

    fn update(
        &self,
        input: ProjectUpdateInput,
    ) -> BoxFuture<'_, Result<Project, ProjectServiceError>> {
        ready(match self.refused_update {
            Some(detail) => Err(ProjectServiceError::Invalid(ProjectInvalidError {
                project_id: input.project_id,
                detail: detail.to_owned(),
            })),
            None => Ok(self.project(&input.project_id)),
        })
    }

    fn clones_are_here(&self) -> bool {
        true
    }

    fn delete(
        &self,
        input: ProjectDeleteInput,
    ) -> BoxFuture<'_, Result<Project, ProjectServiceError>> {
        self.deleted.lock().unwrap().push(input.project_id.clone());
        ready(Ok(self.project(&input.project_id)))
    }

    fn discard_clone<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, ()> {
        self.discarded.lock().unwrap().push(project_id.to_owned());
        ready(())
    }

    fn is_scratch_project<'a>(&'a self, project_id: &'a str) -> BoxFuture<'a, bool> {
        ready(self.scratch && project_id == PROJECT)
    }

    fn ensure_scratch_project(&self) -> BoxFuture<'_, Result<String, String>> {
        ready(Ok(PROJECT.to_owned()))
    }

    fn create_named_project(&self, _name: String) -> BoxFuture<'_, Result<NamedProject, String>> {
        ready(Ok(NamedProject {
            project_id: PROJECT.to_owned(),
            workspace_root: self.workspace_root.clone(),
            commit_error: Some("no identity".to_owned()),
        }))
    }

    fn can_clone(&self) -> bool {
        true
    }

    fn clone_repository(
        &self,
        input: CloneInput,
        options: CloneOptions,
    ) -> BoxFuture<'_, Result<CloneRepositoryResult, String>> {
        let cwd = input.destination_path.clone();
        let unlimited = options.timeout.is_none();
        self.cloned.lock().unwrap().push((input, unlimited));
        ready(Ok(CloneRepositoryResult {
            cwd,
            remote_url: "https://example.test/repo.git".to_owned(),
            repository: None,
        }))
    }

    fn agent_profiles(&self) -> BoxFuture<'_, Option<AgentProfileSnapshot>> {
        let profiles = self
            .profiles
            .iter()
            .map(|(id, name, archived_at)| StoredAgentProfile {
                id: (*id).to_owned(),
                revision: "revision".to_owned(),
                file: AgentProfileFile {
                    fields: AgentProfileFields {
                        name: (*name).to_owned(),
                        ..AgentProfileFields::default()
                    },
                    created_at: "2026-01-01T00:00:00.000Z".to_owned(),
                    updated_at: "2026-01-01T00:00:00.000Z".to_owned(),
                    archived_at: archived_at.map(str::to_owned),
                },
            })
            .collect();
        let snapshot = AgentProfileSnapshot {
            profiles,
            ..AgentProfileSnapshot::default()
        };
        ready(self.read(snapshot).ok())
    }

    fn get_providers(&self) -> BoxFuture<'_, Vec<ServerProvider>> {
        ready(self.providers.clone())
    }

    fn scan_workspace<'a>(
        &'a self,
        _instance_id: &'a str,
        _cwd: &'a str,
    ) -> BoxFuture<'a, Option<Vec<ServerProvider>>> {
        ready(self.scanned.clone())
    }

    fn list_worktree_paths<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, Vec<String>> {
        list_worktree_paths("git", cwd).boxed()
    }

    fn execute_git<'a>(&'a self, run: GitRun<'a>) -> BoxFuture<'a, Option<GitResult>> {
        async move { execute_git("git", &run).await.ok() }.boxed()
    }

    fn check_worktree_base<'a>(
        &'a self,
        input: &'a CheckWorktreeBaseInput,
    ) -> BoxFuture<'a, Result<(), WorktreeBaseError>> {
        ready(
            self.check_base
                .as_ref()
                .map_or(Ok(()), |check| check(input)),
        )
    }

    fn launch_thread(
        &self,
        input: Value,
    ) -> BoxFuture<'_, Result<ThreadLaunchResult, ThreadMessageIntakeError>> {
        self.launched.lock().unwrap().push(input.clone());
        if self.refused_by_ceiling {
            let cause = OrchestratorError::RuntimeModeAboveCeiling {
                command_id: input["commandId"].as_str().unwrap().to_owned(),
                thread_id: input["threadId"].as_str().unwrap().to_owned(),
                refused: CeilingRefusal::Mode,
                runtime_mode: ortres_provider::provider_adapter_input::RuntimeMode::FullAccess,
                max_runtime_mode:
                    ortres_provider::provider_adapter_input::RuntimeMode::ApprovalRequired,
                organization: "Example Corp".to_owned(),
            };
            return ready(Err(ThreadMessageIntakeError::Launch(
                ThreadLaunchFailure::Launch {
                    operation: "create-thread",
                    command_id: String::new(),
                    project_id: String::new(),
                    thread_id: None,
                    cause: cause.into(),
                },
            )));
        }
        ready(Ok(ThreadLaunchResult {
            thread_id: input["threadId"].as_str().unwrap().to_owned(),
            projection: json!({
                "thread": {
                    "id": input["threadId"],
                    "projectId": input["projectId"],
                    "title": input["title"],
                    "modelSelection": input["modelSelection"],
                },
                "runs": if self.launch_run {
                    vec![json!({
                        "id": "run:launched",
                        "userMessageId": input["initialMessage"]["messageId"],
                        "status": "running",
                    })]
                } else {
                    Vec::new()
                },
            }),
            resumed: false,
            sequence: None,
        }))
    }

    fn wait_for_thread(
        &self,
        _input: ThreadManagementWaitInput,
    ) -> BoxFuture<'_, Result<ThreadManagementWaitResult, ThreadManagementError>> {
        ready(Ok(self.wait_result.lock().unwrap().clone().unwrap_or(
            ThreadManagementWaitResult {
                thread_id: String::new(),
                run: None,
                timed_out: true,
                pending_request_ids: None,
                result_run: None,
            },
        )))
    }

    fn dispatch(
        &self,
        command: Value,
    ) -> BoxFuture<'_, Result<OrchestratorV2DispatchResult, ThreadManagementFailure>> {
        self.dispatched.lock().unwrap().push(command);
        ready(Ok(OrchestratorV2DispatchResult {
            sequence: 0,
            stored_events: Vec::new(),
            replayed: false,
        }))
    }
}

fn scope(access: AuthMcpClientAccess, hosted_app_url: Option<&str>) -> McpInvocationScope {
    McpInvocationScope {
        environment_id: "environment".to_owned(),
        capabilities: HashSet::from([McpCapability::Orchestration]),
        issued_at: 0.0,
        request_namespace: "client:session-1".to_owned(),
        thread: None,
        client: Some(McpClientCaller {
            session_id: "session-1".to_owned(),
            label: "Claude Code".to_owned(),
            access,
            linked: false,
            link_expires_at: None,
            narrowed_to: None,
            sender_thread: None,
            hosted_app_url: hosted_app_url.map(str::to_owned),
        }),
        linked_environments: None,
        runtime_mode_ceiling: None,
        workflows: false,
        origin: None,
        forge: None,
    }
}

async fn call_as(
    fake: &Arc<Fake>,
    scope: &McpInvocationScope,
    tool: Tool,
    arguments: Value,
) -> ToolOutcome {
    let ports: Ports = Arc::clone(fake) as _;
    let arguments: Map<String, Value> = arguments.as_object().cloned().unwrap();
    answer(&ports, scope, tool, arguments).await
}

/// What the tool answered, a success or a declared failure.
fn answered(outcome: ToolOutcome) -> Value {
    match outcome {
        ToolOutcome::Success(value) | ToolOutcome::Failure(value) => value,
        ToolOutcome::DeferredTool => panic!("the call went to Node"),
        ToolOutcome::Content { .. }
        | ToolOutcome::ContentError { .. }
        | ToolOutcome::ErrorText(_)
        | ToolOutcome::Defect => {
            panic!("the call died")
        }
    }
}

async fn call(fake: &Arc<Fake>, tool: Tool, arguments: Value) -> Value {
    let scope = scope(AuthMcpClientAccess::FullAccess, None);
    answered(call_as(fake, &scope, tool, arguments).await)
}

async fn launch(fake: &Arc<Fake>, access: AuthMcpClientAccess, arguments: Value) -> Value {
    let scope = scope(access, None);
    answered(call_as(fake, &scope, Tool::ThreadLaunch, arguments).await)
}

fn with_default_mode(mode: &str) -> Arc<Fake> {
    Arc::new(Fake::default().with("defaultRuntimeMode", json!(mode)))
}

#[tokio::test]
async fn a_launch_can_wake_its_caller_once_when_its_run_ends() {
    let fake = Arc::new(Fake {
        caller_shell: Mutex::new(Some(json!({
            "id": "caller",
            "projectId": PROJECT,
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "modelSelection": model(),
            "deletedAt": null,
            "archivedAt": null,
        }))),
        wait_result: Mutex::new(Some(ThreadManagementWaitResult {
            thread_id: "thread".to_owned(),
            run: None,
            timed_out: false,
            pending_request_ids: None,
            result_run: Some(json!({ "id": "run:launched", "status": "completed" })),
        })),
        launch_run: true,
        ..Fake::default()
    });
    let mut scope = scope(AuthMcpClientAccess::FullAccess, None);
    scope.thread = Some(McpThreadCaller {
        thread_id: "caller".to_owned(),
        provider_session_id: "session".to_owned(),
        provider_instance_id: "claudeAgent".to_owned(),
        subagent: false,
    });

    let launched = answered(
        call_as(
            &fake,
            &scope,
            Tool::ThreadLaunch,
            json!({
                "projectId": PROJECT,
                "title": "Wake me",
                "message": "go",
                "notifyOnCompletion": true,
            }),
        )
        .await,
    );
    assert_eq!(launched["runId"], "run:launched");
    let thread_id = launched["threadId"].as_str().unwrap().to_owned();
    for _ in 0..100 {
        if !fake.dispatched.lock().unwrap().is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }
    let dispatched = fake.dispatched.lock().unwrap().clone();
    assert_eq!(dispatched.len(), 1);
    let notice = &dispatched[0];
    assert_eq!(notice["type"], "message.dispatch");
    assert_eq!(notice["threadId"], "caller");
    assert_eq!(
        notice["commandId"],
        format!("server:launch-notice:here:{thread_id}:run:launched")
    );
    assert_eq!(
        notice["messageId"],
        format!("message:launch-notice:here:{thread_id}:run:launched")
    );
    assert_eq!(notice["notification"]["source"]["kind"], "system");
    assert_eq!(notice["notification"]["outcome"], "completed");
    assert_eq!(
        notice["notification"]["summary"],
        "Launched thread completed"
    );
    assert_eq!(notice["dispatchMode"]["type"], "queue_after_active");
    assert!(
        notice["text"]
            .as_str()
            .unwrap()
            .contains("ended: completed"),
        "{notice}"
    );

    let quiet = answered(
        call_as(
            &fake,
            &scope,
            Tool::ThreadLaunch,
            json!({ "projectId": PROJECT, "title": "Quiet", "message": "go" }),
        )
        .await,
    );
    assert!(quiet["threadId"].is_string());
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(fake.dispatched.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_client_launches_with_the_projects_default_model_and_mode_capped_at_its_ceiling() {
    use AuthMcpClientAccess::{AutoAcceptEdits, FullAccess};
    let fix = |extra: Value| {
        let mut arguments = json!({ "title": "Fix", "projectId": PROJECT });
        for (key, value) in extra.as_object().unwrap() {
            arguments[key] = value.clone();
        }
        arguments
    };

    let below = with_default_mode("approval-required");
    let result = launch(&below, FullAccess, fix(json!({ "message": "Fix the bug" }))).await;
    let launched = below.launched();
    let thread = launched[0]["threadId"].as_str().unwrap();
    assert_eq!(result["projectId"], PROJECT);
    assert_eq!(result["modelSelection"], model());
    assert_eq!(
        result["link"],
        format!("[Fix](t3-thread://v2/environment/{thread})")
    );
    assert_eq!(launched[0]["runtimeMode"], "approval-required");
    assert_eq!(launched[0]["initialMessage"].get("senderThreadId"), None);
    assert_eq!(launched[0].get("generateTitle"), None);
    assert_eq!(launched[0]["titleRenamed"], true);

    let titled = with_default_mode("full-access");
    let arguments = fix(json!({ "generateTitle": true, "message": "Fix the bug" }));
    launch(&titled, FullAccess, arguments).await;
    assert_eq!(titled.launched()[0]["generateTitle"], true);
    assert_eq!(titled.launched()[0].get("titleRenamed"), None);

    for message in [None, Some(""), Some(" \n ")] {
        let idle = with_default_mode("full-access");
        let mut arguments = fix(json!({ "generateTitle": true }));
        if let Some(message) = message {
            arguments["message"] = json!(message);
        }
        let result = launch(&idle, FullAccess, arguments).await;
        assert_eq!(result["code"], "invalid_request");
        assert!(idle.launched().is_empty());
    }

    let above = with_default_mode("full-access");
    let hosted = scope(AutoAcceptEdits, Some("https://t3.example.com"));
    let result = call_as(&above, &hosted, Tool::ThreadLaunch, fix(json!({}))).await;
    let result = answered(result);
    assert_eq!(above.launched()[0]["runtimeMode"], "auto-accept-edits");
    let thread = above.launched()[0]["threadId"].as_str().unwrap().to_owned();
    assert_eq!(
        result["link"],
        format!(
            "https://t3.example.com/threads/environment/{}",
            ortres_shared::agent_awareness::encode_uri_component(&thread)
        )
    );

    let requested = with_default_mode("approval-required");
    launch(
        &requested,
        FullAccess,
        fix(json!({ "runtimeMode": "auto" })),
    )
    .await;
    assert_eq!(requested.launched()[0]["runtimeMode"], "auto");

    let escalated = with_default_mode("auto-accept-edits");
    let arguments = fix(json!({ "runtimeMode": "full-access" }));
    let result = launch(&escalated, AutoAcceptEdits, arguments).await;
    assert_eq!(result["code"], "runtime_mode_escalation_denied");
    assert!(escalated.launched().is_empty());

    let untargeted = with_default_mode("full-access");
    let result = launch(&untargeted, FullAccess, json!({ "title": "Fix" })).await;
    assert_eq!(result["code"], "target_required");

    let chosen = json!({ "instanceId": "codex", "model": "gpt-settings" });
    let from_settings = Arc::new(
        Fake::default()
            .with("projectSettingsFolded", json!(true))
            .with(
                "projectSettingsOverrides",
                json!({ PROJECT: { "defaultModelSelection": chosen } }),
            ),
    );
    launch(&from_settings, FullAccess, fix(json!({}))).await;
    assert_eq!(from_settings.launched()[0]["modelSelection"], chosen);

    // An administrator's ceiling the orchestrator enforces is named, not reported as unavailable.
    let managed = Arc::new(Fake {
        refused_by_ceiling: true,
        ..Fake::default()
    });
    let result = launch(&managed, FullAccess, fix(json!({}))).await;
    assert_eq!(result["code"], "invalid_request");
    assert_eq!(
        result["message"],
        "Example Corp limits threads to Supervised."
    );
}

#[tokio::test]
async fn a_launch_steps_an_inherited_mode_down_to_the_providers_and_refuses_one_it_lacks() {
    let pi = || {
        Arc::new(Fake {
            providers: vec![json!({
                "instanceId": "claudeAgent",
                "supportedRuntimeModes": ["approval-required", "auto-accept-edits", "full-access"],
            })],
            ..Fake::default()
        })
    };
    let arguments = |mode: Option<&str>| {
        let mut arguments = json!({ "title": "Fix", "projectId": PROJECT });
        if let Some(mode) = mode {
            arguments["runtimeMode"] = json!(mode);
        }
        arguments
    };
    let inherited = pi();
    launch(&inherited, AuthMcpClientAccess::Auto, arguments(None)).await;
    assert_eq!(inherited.launched()[0]["runtimeMode"], "auto-accept-edits");

    let requested = pi();
    let result = launch(
        &requested,
        AuthMcpClientAccess::Auto,
        arguments(Some("auto")),
    )
    .await;
    assert_eq!(result["code"], "invalid_request");
    assert!(requested.launched().is_empty());

    let offered = pi();
    let asked = arguments(Some("approval-required"));
    launch(&offered, AuthMcpClientAccess::Auto, asked).await;
    assert_eq!(offered.launched()[0]["runtimeMode"], "approval-required");
}

/// Two providers of one model each; the project's folder adds a second one to Codex.
fn advertised() -> Vec<ServerProvider> {
    let gpt = json!({ "slug": "gpt-5.4", "name": "GPT" });
    vec![
        json!({
            "instanceId": "claudeAgent",
            "models": [{
                "slug": "claude-opus",
                "name": "Opus",
                "aliases": ["opus"],
                "capabilities": { "optionDescriptors": [
                    {
                        "id": "effort",
                        "role": "reasoning",
                        "label": "Effort",
                        "type": "select",
                        "options": [
                            { "id": "high", "label": "High" },
                            { "id": "xhigh", "label": "Extra High" },
                        ],
                    },
                    { "id": "ultracode", "label": "Ultracode", "type": "boolean" },
                ] },
            }],
        }),
        json!({
            "instanceId": "codex",
            "models": [gpt],
            "workspaceSnapshots": [{
                "cwd": "/projects/client-target",
                "models": [gpt, { "slug": "folder-local", "name": "Local" }],
            }],
        }),
    ]
}

fn naming(instance_id: &str, model: &str) -> Value {
    json!({
        "title": "Fix",
        "projectId": PROJECT,
        "modelSelection": { "instanceId": instance_id, "model": model },
    })
}

#[tokio::test]
async fn a_launch_names_an_advertised_model_and_leaves_an_unknown_one_to_nodes_scan() {
    let fake = Arc::new(Fake {
        providers: advertised(),
        ..Fake::default()
    });
    let scope = scope(AuthMcpClientAccess::Auto, None);
    for (instance_id, model) in [("claudeAgent", "claude-unadvertised"), ("codex", "opus")] {
        let named = naming(instance_id, model);
        let outcome = call_as(&fake, &scope, Tool::ThreadLaunch, named).await;
        assert!(matches!(outcome, ToolOutcome::DeferredTool));
    }
    // The scratch project is made by then, so Node cannot take over.
    let mut scratch = naming("codex", "opus");
    scratch.as_object_mut().unwrap().shift_remove("projectId");
    scratch["scratch"] = json!(true);
    let refused = launch(&fake, AuthMcpClientAccess::Auto, scratch).await;
    assert_eq!(refused["code"], "model_unavailable");
    assert!(fake.launched().is_empty());

    for (instance_id, model) in [
        ("claudeAgent", "Opus"),
        ("codex", "folder-local"),
        ("unlisted", "any"),
    ] {
        let named = naming(instance_id, model);
        let result = launch(&fake, AuthMcpClientAccess::Auto, named.clone()).await;
        assert_eq!(result["modelSelection"], named["modelSelection"]);
    }
    assert_eq!(fake.launched().len(), 3);
}

#[tokio::test]
async fn a_launch_scans_the_folder_for_an_unknown_model_where_it_can() {
    let mut providers = advertised();
    providers[1]["workspaceSnapshots"] = json!([]);
    let fake = Arc::new(Fake {
        providers,
        scanned: Some(advertised()),
        ..Fake::default()
    });
    let named = naming("codex", "folder-local");
    launch(&fake, AuthMcpClientAccess::Auto, named).await;
    assert_eq!(fake.launched().len(), 1);
    let refused = launch(&fake, AuthMcpClientAccess::Auto, naming("codex", "opus")).await;
    assert_eq!(refused["code"], "model_unavailable");
}

#[tokio::test]
async fn a_launch_rejects_undeclared_options_and_normalizes_legacy_ultracode_effort() {
    let fake = Arc::new(Fake {
        providers: advertised(),
        ..Fake::default()
    });
    let launch_with = async |options: Value| {
        let mut named = naming("claudeAgent", "claude-opus");
        named["modelSelection"]["options"] = options;
        launch(&fake, AuthMcpClientAccess::Auto, named).await
    };
    let refused = launch_with(json!([{ "id": "thought_level", "value": "high" }])).await;
    assert_eq!(refused["code"], "invalid_request");
    let message = refused["message"].as_str().unwrap();
    assert!(message.contains("Unknown option thought_level"));
    assert!(fake.launched().is_empty());

    launch_with(json!([{ "id": "effort", "value": "ultracode" }])).await;
    assert_eq!(
        fake.launched()[0]["modelSelection"]["options"],
        json!([{ "id": "effort", "value": "xhigh" }, { "id": "ultracode", "value": true }])
    );
}

#[tokio::test]
async fn a_replayed_launch_does_not_check_the_model_it_names() {
    let fake = Arc::new(Fake {
        providers: advertised(),
        ..Fake::default()
    });
    let mut keyed = naming("claudeAgent", "claude-opus");
    keyed["clientRequestId"] = json!("k");
    launch(&fake, AuthMcpClientAccess::Auto, keyed).await;
    let mut retried = naming("codex", "opus");
    retried["clientRequestId"] = json!("k");
    let result = launch(&fake, AuthMcpClientAccess::Auto, retried).await;
    assert_eq!(result["projectId"], PROJECT);
    assert_eq!(fake.launched().len(), 2);
}

#[tokio::test]
async fn a_launch_retried_with_the_same_client_request_id_replays_the_first_one() {
    let fake = Arc::new(Fake::default());
    for key in [Some("fix-1"), Some("fix-1"), Some("fix-2"), None, None] {
        let mut arguments =
            json!({ "title": "Fix", "projectId": PROJECT, "message": "Fix the bug" });
        if let Some(key) = key {
            arguments["clientRequestId"] = json!(key);
        }
        launch(&fake, AuthMcpClientAccess::Auto, arguments).await;
    }
    let ids: Vec<(Value, Value)> = fake
        .launched()
        .iter()
        .map(|launch| (launch["commandId"].clone(), launch["threadId"].clone()))
        .collect();
    assert_eq!(ids[0], ids[1]);
    let command = ids[0].0.as_str().unwrap();
    let digest = command.strip_prefix("mcp:launch:").unwrap();
    assert!(digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_ne!(ids[2], ids[0]);
    assert_ne!(ids[3], ids[4]);
}

#[tokio::test]
async fn a_launch_key_of_any_length_gives_a_short_id() {
    let fake = Arc::new(Fake::default());
    let arguments = json!({
        "title": "Fix", "projectId": PROJECT, "clientRequestId": "\u{e9}".repeat(256),
    });
    launch(&fake, AuthMcpClientAccess::Auto, arguments).await;
    assert_eq!(
        fake.launched()[0]["commandId"].as_str().unwrap().len(),
        "mcp:launch:".len() + 64
    );
}

#[tokio::test]
async fn a_retried_launch_replays_after_the_project_loses_its_default_model() {
    let fake = Arc::new(Fake::default());
    let arguments = json!({ "title": "Fix", "projectId": PROJECT, "clientRequestId": "fix-1" });
    launch(&fake, AuthMcpClientAccess::Auto, arguments.clone()).await;
    *fake.default_model.lock().unwrap() = None;
    let retried = launch(&fake, AuthMcpClientAccess::Auto, arguments).await;
    assert_eq!(retried["projectId"], PROJECT);
    assert_eq!(retried["modelSelection"], model());
    let launched = fake.launched();
    assert_eq!(launched[0]["threadId"], launched[1]["threadId"]);
}

fn git(cwd: &std::path::Path, args: &[&str]) {
    let done = Command::new("git")
        .args(["-c", "user.email=t@t", "-c", "user.name=t"])
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(done.status.success(), "git {args:?}");
}

/// Git registers resolved paths, so the tests work in one.
fn resolved_temp() -> (tempfile::TempDir, std::path::PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    // Windows resolves to a `\\?\` path, which Git does not take.
    let text = root.to_string_lossy();
    let root = std::path::PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text));
    (temp, root)
}

#[tokio::test]
async fn a_launch_binds_only_an_existing_checkout_that_is_one_of_the_projects_worktrees() {
    let (_temp, root) = resolved_temp();
    let (repo, worktree, outside) = (
        root.join("repo"),
        root.join("feature"),
        root.join("outside"),
    );
    std::fs::create_dir(&repo).unwrap();
    std::fs::create_dir(&outside).unwrap();
    git(&repo, &["init", "-b", "main"]);
    git(&repo, &["commit", "--allow-empty", "-m", "init"]);
    git(
        &repo,
        &[
            "worktree",
            "add",
            "-b",
            "feature",
            worktree.to_str().unwrap(),
        ],
    );
    let fake = Arc::new(Fake {
        workspace_root: repo.to_string_lossy().into_owned(),
        ..Fake::default()
    });
    let into = async |path: &std::path::Path, key: Option<&str>| {
        let mut arguments = json!({
            "title": "Fix", "projectId": PROJECT,
            "workspaceStrategy": { "type": "existing_worktree", "worktreePath": path },
        });
        if let Some(key) = key {
            arguments["clientRequestId"] = json!(key);
        }
        launch(&fake, AuthMcpClientAccess::Auto, arguments).await
    };

    assert_eq!(
        into(&worktree, Some("existing-checkout")).await["projectId"],
        PROJECT
    );
    assert_eq!(
        into(&outside, Some("existing-checkout")).await["code"],
        "invalid_request"
    );
    assert_eq!(into(&repo, None).await["projectId"], PROJECT);
    let climbed = worktree.join("..").join("outside");
    for elsewhere in [outside.as_path(), climbed.as_path(), root.as_path()] {
        assert_eq!(into(elsewhere, None).await["code"], "invalid_request");
    }
    // The thread keeps the registered worktree path when launched through a link to it.
    let mut bound = vec![worktree.clone(), repo.clone()];
    #[cfg(unix)]
    {
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&worktree, &alias).unwrap();
        assert_eq!(into(&alias, None).await["projectId"], PROJECT);
        bound.push(worktree.clone());
    }
    let paths: Vec<std::path::PathBuf> = fake
        .launched()
        .iter()
        .map(|launch| {
            launch["workspaceStrategy"]["worktreePath"]
                .as_str()
                .unwrap()
        })
        .map(std::path::PathBuf::from)
        .collect();
    assert_eq!(paths, bound);

    std::fs::remove_dir_all(&worktree).unwrap();
    std::fs::create_dir(&worktree).unwrap();
    assert_eq!(into(&worktree, None).await["code"], "invalid_request");
}

fn base_ref_error(input: &CheckWorktreeBaseInput, base_ref: &str) -> WorktreeBaseError {
    WorktreeBaseError::BaseRef {
        project_id: input.project_id.clone(),
        project_title: "Client target".to_owned(),
        workspace_root: "/projects/client-target".to_owned(),
        base_ref: base_ref.to_owned(),
        cause: None,
    }
}

fn worktree(base_ref: &str, branch: Option<&str>) -> Value {
    let mut arguments = json!({
        "title": "Fix", "projectId": PROJECT,
        "workspaceStrategy": {
            "type": "worktree", "baseRef": base_ref, "startFromOrigin": false,
        },
    });
    if let Some(branch) = branch {
        arguments["workspaceStrategy"]["branch"] = json!(branch);
    }
    arguments
}

#[tokio::test]
async fn a_launch_into_a_new_worktree_creates_nothing_when_its_base_ref_has_no_commit() {
    let check: BaseCheck = Box::new(|input| {
        let strategy = serde_json::to_value(&input.workspace_strategy).unwrap();
        if strategy["baseRef"] == "t3/renamed" {
            return Err(base_ref_error(input, "t3/renamed"));
        }
        if strategy["branch"] == "feature/taken" {
            return Err(WorktreeBaseError::BranchExists {
                project_id: input.project_id.clone(),
                project_title: "Client target".to_owned(),
                branch: "feature/taken".to_owned(),
            });
        }
        Ok(())
    });
    let fake = Arc::new(Fake {
        check_base: Some(check),
        ..Fake::default()
    });
    let auto = AuthMcpClientAccess::Auto;

    let refused = launch(&fake, auto, worktree("t3/renamed", None)).await;
    assert_eq!(refused["code"], "invalid_request");
    let message = refused["message"].as_str().unwrap();
    assert!(message.contains("Base ref \"t3/renamed\" does not resolve to a commit in project \"Client target\" (/projects/client-target). No thread was created. Pass a branch, tag, or commit that exists there"), "{message}");
    let taken = launch(&fake, auto, worktree("main", Some("feature/taken"))).await;
    assert_eq!(
        taken["message"],
        "Branch \"feature/taken\" already exists in project \"Client target\". No thread was created. Pass a branch name that does not exist yet, or omit branch to get a generated name."
    );
    assert!(fake.launched().is_empty());

    let done = launch(&fake, auto, worktree("main", None)).await;
    assert_eq!(done["projectId"], PROJECT);
    assert_eq!(fake.launched().len(), 1);
}

#[tokio::test]
async fn a_worktree_launch_that_omits_start_from_origin_follows_the_new_worktree_setting() {
    for (setting, given, expected) in [
        (true, None, true),
        (false, None, false),
        (true, Some(false), false),
    ] {
        let checked: Arc<Mutex<Vec<Value>>> = Arc::default();
        let seen = Arc::clone(&checked);
        let check: BaseCheck = Box::new(move |input| {
            let strategy = serde_json::to_value(&input.workspace_strategy).unwrap();
            seen.lock().unwrap().push(strategy);
            Ok(())
        });
        let mut fake = Fake::default().with("newWorktreesStartFromOrigin", json!(setting));
        fake.check_base = Some(check);
        let fake = Arc::new(fake);
        let mut arguments = json!({
            "title": "Fix", "projectId": PROJECT,
            "workspaceStrategy": { "type": "worktree", "baseRef": "main" },
        });
        if let Some(given) = given {
            arguments["workspaceStrategy"]["startFromOrigin"] = json!(given);
        }
        launch(&fake, AuthMcpClientAccess::Auto, arguments).await;

        let strategy = json!({
            "type": "worktree", "baseRef": "main", "startFromOrigin": expected,
        });
        assert_eq!(*checked.lock().unwrap(), vec![strategy.clone()]);
        assert_eq!(fake.launched()[0]["workspaceStrategy"], strategy);
    }
}

#[tokio::test]
async fn a_launch_that_omits_its_workspace_follows_the_new_threads_in_a_worktree_default() {
    for source in ["setting", "t3.json"] {
        let (_temp, repo) = resolved_temp();
        git(&repo, &["init", "-b", "main"]);
        git(&repo, &["commit", "--allow-empty", "-m", "init"]);
        let mut fake = Fake {
            workspace_root: repo.to_string_lossy().into_owned(),
            ..Fake::default()
        };
        if source == "setting" {
            fake = fake.with("defaultThreadEnvMode", json!("worktree"));
        } else {
            let file = json!({ "defaultThreadEnvMode": "worktree" }).to_string();
            std::fs::write(repo.join("t3.json"), file).unwrap();
        }
        let fake = Arc::new(fake);
        for strategy in [None, Some(json!({ "type": "root" }))] {
            let mut arguments = json!({ "title": "Fix", "projectId": PROJECT });
            if let Some(strategy) = strategy {
                arguments["workspaceStrategy"] = strategy;
            }
            launch(&fake, AuthMcpClientAccess::Auto, arguments).await;
        }
        let types: Vec<Value> = fake
            .launched()
            .iter()
            .map(|launch| launch["workspaceStrategy"]["type"].clone())
            .collect();
        assert_eq!(types, [json!("worktree"), json!("root")], "{source}");
    }
}

#[tokio::test]
async fn a_defaulted_worktree_launch_stays_shared_only_when_git_says_head_has_no_commit() {
    for (checkout, expected) in [
        ("not a repository", Some("root")),
        ("no commit yet", Some("root")),
        ("branch tip object missing", Some("worktree")),
        ("git refuses the repository", None),
    ] {
        let (_temp, repo) = resolved_temp();
        let fake = Fake {
            workspace_root: repo.to_string_lossy().into_owned(),
            ..Fake::default()
        };
        let fake = Arc::new(fake.with("defaultThreadEnvMode", json!("worktree")));
        if checkout != "not a repository" {
            git(&repo, &["init", "-b", "main"]);
        }
        if checkout == "branch tip object missing" {
            let tip = format!("{}\n", "1".repeat(40));
            std::fs::write(repo.join(".git/refs/heads/main"), tip).unwrap();
        }
        if checkout == "git refuses the repository" {
            git(&repo, &["commit", "--allow-empty", "-m", "init"]);
            // Git quotes the broken file's path; that path must not read as "not a repository".
            let broken = repo.join("not a git repository");
            std::fs::write(&broken, "[core\n").unwrap();
            let include = broken.to_string_lossy().replace('\\', "/");
            std::fs::write(
                repo.join(".git/config"),
                format!("[include]\n\tpath = {include}\n"),
            )
            .unwrap();
        }
        let arguments = json!({ "title": "Fix", "projectId": PROJECT });
        let result = launch(&fake, AuthMcpClientAccess::Auto, arguments).await;
        let types: Vec<Value> = fake
            .launched()
            .iter()
            .map(|launch| launch["workspaceStrategy"]["type"].clone())
            .collect();
        match expected {
            None => {
                assert_eq!(result["code"], "orchestration_error", "{checkout}");
                assert!(types.is_empty(), "{checkout}");
            }
            Some(expected) => assert_eq!(types, [json!(expected)], "{checkout}"),
        }
    }
}

#[tokio::test]
async fn a_launch_into_a_new_worktree_creates_nothing_when_its_branch_collides() {
    let check: BaseCheck = Box::new(|input| {
        Err(WorktreeBaseError::BranchConflict {
            project_id: input.project_id.clone(),
            project_title: "Client target".to_owned(),
            branch: "werkstatt/baseline".to_owned(),
            conflicting_branch: "werkstatt".to_owned(),
        })
    });
    let fake = Arc::new(Fake {
        check_base: Some(check),
        ..Fake::default()
    });
    let refused = launch(
        &fake,
        AuthMcpClientAccess::Auto,
        worktree("main", Some("werkstatt/baseline")),
    )
    .await;
    assert_eq!(refused["code"], "invalid_request");
    assert_eq!(
        refused["message"],
        "Branch \"werkstatt/baseline\" cannot be created in project \"Client target\": branch \"werkstatt\" exists. No thread was created. Use a name that does not nest under or contain an existing branch, such as \"werkstatt-baseline\"."
    );
    assert!(fake.launched().is_empty());
}

#[tokio::test]
async fn a_launch_into_an_unknown_project_says_the_project_was_not_found() {
    let fake = Arc::new(Fake::default());
    for strategy in [
        None,
        Some(json!({ "type": "worktree", "baseRef": "main", "startFromOrigin": false })),
    ] {
        let mut arguments =
            json!({ "title": "Fix", "message": "Fix the bug", "projectId": "current" });
        if let Some(strategy) = strategy {
            arguments["workspaceStrategy"] = strategy;
        }
        let result = launch(&fake, AuthMcpClientAccess::Auto, arguments).await;
        assert_eq!(result["code"], "invalid_request");
        assert_eq!(result["message"], "The project was not found.");
    }
    assert!(fake.launched().is_empty());
}

#[tokio::test]
async fn a_retried_worktree_launch_replays_after_its_base_ref_is_gone() {
    let exists = Arc::new(Mutex::new(true));
    let base = Arc::clone(&exists);
    let check: BaseCheck = Box::new(move |input| {
        if *base.lock().unwrap() {
            Ok(())
        } else {
            Err(base_ref_error(input, "feature"))
        }
    });
    let fake = Arc::new(Fake {
        check_base: Some(check),
        ..Fake::default()
    });
    let mut arguments = worktree("feature", None);
    arguments["clientRequestId"] = json!("fix-worktree");
    launch(&fake, AuthMcpClientAccess::Auto, arguments.clone()).await;
    *exists.lock().unwrap() = false;
    let retried = launch(&fake, AuthMcpClientAccess::Auto, arguments).await;
    assert_eq!(retried["projectId"], PROJECT);
    let launched = fake.launched();
    assert_eq!(launched[0]["threadId"], launched[1]["threadId"]);
}

#[tokio::test]
async fn a_client_launches_with_the_fallback_for_an_exhausted_default() {
    let fallback = json!({ "instanceId": "codex", "model": "gpt-6.1-sol" });
    let provider = |driver: &str| {
        json!({
            "instanceId": driver, "driver": driver, "enabled": true, "installed": true,
            "status": "ready", "version": null, "auth": { "status": "authenticated" },
            "checkedAt": "2026-01-01T00:00:00Z", "models": [], "slashCommands": [], "skills": [],
        })
    };
    let mut exhausted = provider("claudeAgent");
    exhausted["usageLimits"] = json!({
        "checkedAt": "2026-01-01T00:00:00Z",
        "windows": [{ "id": "session", "kind": "session", "label": "Session", "usedPercent": 100 }],
    });
    let mut fake = Fake::default().with("fallbackModelSelection", fallback.clone());
    fake.providers = vec![exhausted, provider("codex")];
    let fake = Arc::new(fake);
    let arguments = json!({ "projectId": PROJECT, "title": "Fallback" });
    let result = launch(&fake, AuthMcpClientAccess::FullAccess, arguments).await;
    assert_eq!(result["modelSelection"], fallback);
    assert_eq!(fake.launched()[0]["modelSelection"], fallback);
}

#[tokio::test]
async fn creating_a_project_through_mcp_refuses_a_model_default_instead_of_dropping_it() {
    let fake = Arc::new(Fake::default());
    let refused = call(
        &fake,
        Tool::Create,
        json!({
            "title": "client-target",
            "workspaceRoot": "/projects/client-target",
            "defaultModelSelection": model(),
        }),
    )
    .await;
    assert_eq!(refused["code"], "invalid_request");
    let message = refused["message"].as_str().unwrap();
    assert!(message.contains("t3_project_update"), "{message}");
    assert!(fake.created.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_agents_clone_is_not_cut_off_while_git_is_still_transferring() {
    let fake = Arc::new(Fake::default());
    let arguments = json!({
        "remoteUrl": "https://example.test/repo.git", "destinationPath": "/tmp/t3-mcp-clone/repo",
    });
    let result = call(&fake, Tool::Clone, arguments).await;
    assert_eq!(
        result,
        json!({
            "cwd": "/tmp/t3-mcp-clone/repo",
            "remoteUrl": "https://example.test/repo.git",
            "repository": null,
        })
    );
    // No deadline is what keeps a long transfer alive.
    assert!(fake.cloned.lock().unwrap()[0].1);
}

#[tokio::test]
async fn deleting_a_project_also_discards_its_clone_record() {
    let fake = Arc::new(Fake::default());
    call(&fake, Tool::Delete, json!({ "projectId": PROJECT })).await;
    assert_eq!(*fake.deleted.lock().unwrap(), [PROJECT]);
    assert_eq!(*fake.discarded.lock().unwrap(), [PROJECT]);
}

#[tokio::test]
async fn an_agent_cannot_delete_the_built_in_scratch_project_even_with_force() {
    let fake = Arc::new(Fake {
        scratch: true,
        ..Fake::default()
    });
    let arguments = json!({ "projectId": PROJECT, "force": true });
    let refused = call(&fake, Tool::Delete, arguments).await;
    assert!(fake.deleted.lock().unwrap().is_empty());
    assert_eq!(refused["code"], "invalid_request");
    assert!(refused["message"].as_str().unwrap().contains("scratch"));
}

#[tokio::test]
async fn reading_a_project_shows_the_default_model_and_actions_saved_in_settings() {
    let chosen = json!({ "instanceId": "claudeAgent", "model": "claude-sonnet" });
    let scripts = json!([{
        "id": "test", "name": "Test", "command": "pnpm test", "icon": "test",
        "runOnWorktreeCreate": false,
    }]);
    let fake = Arc::new(
        Fake::default()
            .with("projectSettingsFolded", json!(true))
            .with(
                "projectSettingsOverrides",
                json!({ PROJECT: {
                    "defaultModelSelection": chosen, "defaultProjectScripts": scripts,
                } }),
            ),
    );
    let read = call(&fake, Tool::Read, json!({ "projectId": PROJECT })).await;
    assert_eq!(read["defaultModelSelection"], chosen);
    assert_eq!(read["scripts"], scripts);
}

#[tokio::test]
async fn a_project_update_or_create_that_is_refused_tells_the_agent_why() {
    let detail = "Project monograms must contain at most two characters.";
    let fake = Arc::new(Fake {
        refused_update: Some(detail),
        ..Fake::default()
    });
    let arguments = json!({
        "projectId": PROJECT,
        "projectIcon": { "kind": "monogram", "text": "ABC", "color": "blue" },
    });
    let refused = call(&fake, Tool::Update, arguments).await;
    assert_eq!(refused["code"], "invalid_request");
    assert_eq!(refused["message"], detail);

    // A project started from its title has no folder yet for tracked folders to be checked against.
    let arguments = json!({
        "title": "Wrapper", "trackedFolders": [{ "path": "/repos/api", "name": "api" }],
    });
    let dropped = call(&fake, Tool::Create, arguments).await;
    assert_eq!(dropped["code"], "invalid_request");
}

async fn launch_as_profile(archived_at: Option<&'static str>, asked: &str) -> (Arc<Fake>, Value) {
    let fake = Arc::new(Fake {
        profiles: vec![("reviewer", "Reviewer", archived_at)],
        ..Fake::default()
    });
    let arguments = json!({
        "projectId": PROJECT, "title": "Profile launch", "message": "Audit the diff",
        "agentProfile": asked,
    });
    let result = launch(&fake, AuthMcpClientAccess::FullAccess, arguments).await;
    (fake, result)
}

#[tokio::test]
async fn starts_a_thread_as_a_known_agent_profile() {
    let (fake, result) = launch_as_profile(None, "reviewer").await;
    assert!(result["threadId"].is_string());
    assert_eq!(fake.launched()[0]["agentProfileId"], "reviewer");
}

#[tokio::test]
async fn refuses_an_unknown_agent_profile_before_starting_a_thread() {
    let (fake, result) = launch_as_profile(None, "missing").await;
    assert_eq!(result["code"], "invalid_request");
    let message = result["message"].as_str().unwrap();
    assert!(message.contains("No agent profile \"missing\" exists"));
    assert!(fake.launched().is_empty());
}

#[tokio::test]
async fn refuses_an_archived_agent_profile_before_starting_a_thread() {
    let (fake, result) = launch_as_profile(Some("2026-01-01T00:00:00.000Z"), "reviewer").await;
    assert_eq!(result["code"], "invalid_request");
    let message = result["message"].as_str().unwrap();
    assert!(message.contains("\"Reviewer\" is archived"));
    assert!(fake.launched().is_empty());
}

#[tokio::test]
async fn lists_launchable_agent_profiles_by_id_and_name_only() {
    let fake = Arc::new(Fake {
        profiles: vec![
            ("reviewer", "Reviewer", None),
            ("old", "Old reviewer", Some("2026-01-01T00:00:00.000Z")),
        ],
        ..Fake::default()
    });
    let result = call(&fake, Tool::AgentProfiles, json!({})).await;
    assert_eq!(
        result,
        json!({ "profiles": [{ "id": "reviewer", "name": "Reviewer", "archived": false }] })
    );
}

#[tokio::test]
async fn a_failed_read_is_an_unavailable_operation() {
    let fake = Arc::new(Fake {
        unreadable: true,
        ..Fake::default()
    });
    for (tool, arguments) in [
        (Tool::AgentProfiles, json!({})),
        (Tool::List, json!({})),
        (Tool::Read, json!({ "projectId": PROJECT })),
    ] {
        let failure = call(&fake, tool, arguments).await;
        assert_eq!(failure["message"], "The operation could not be completed.");
    }
}
