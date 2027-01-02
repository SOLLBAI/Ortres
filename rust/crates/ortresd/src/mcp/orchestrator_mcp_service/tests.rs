#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used, dead_code)]

//! The thread tools over the composed runtime on a database in memory, with no agent behind it.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use futures::future::BoxFuture;
use ortres_orchestration::event_sink::write_effect::CommitProjectCommandInput;
use ortres_orchestration::provider_adapter_registry;
use ortres_orchestration::provider_session_manager::RuntimeClock;
use ortres_orchestration::runtime_layer::{OrchestrationRuntime, RuntimeStores, layer};
use ortres_orchestration::sql_client::SqlClient;
use ortres_provider::provider_acp_registry::server_driver::CHECKING_AGENT;
use ortres_provider::provider_adapter_error::ProviderAdapterV2Error;
use ortres_provider::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2, ProviderAdapterV2SessionRuntime,
};
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::inputs::Arguments;
use super::*;
use crate::auth::pairing_grant_store::AuthMcpClientAccess;
use crate::mcp::mcp_invocation_context::{McpClientCaller, McpThreadCaller};
use crate::project::project_service::test_fixture::{NoHosts, database};

#[allow(clippy::duplicate_mod)]
#[path = "../../provider/codex_adapter_v2/adapter_tests/orchestrator_host.rs"]
mod host;

type Answer<T> = BoxFuture<'static, std::result::Result<T, ProviderAdapterV2Error>>;

pub(crate) const PROJECT: &str = "project-1";
const AT: &str = "2026-05-01T00:00:00.000Z";
const AT_MS: i64 = 1_777_593_600_000;

struct SilentAdapter;

impl ProviderAdapterV2 for SilentAdapter {
    fn instance_id(&self) -> &str {
        "codex"
    }

    fn driver(&self) -> &str {
        "codex"
    }

    fn get_capabilities(&self) -> Answer<Value> {
        Box::pin(async { Ok(capabilities()) })
    }

    fn plan_selection_transition(&self, _input: Value) -> Answer<Value> {
        Box::pin(async { Ok(json!({ "type": "apply_on_next_turn" })) })
    }

    fn open_session(
        &self,
        _input: ProviderAdapterV2OpenSessionInput,
    ) -> Answer<Arc<dyn ProviderAdapterV2SessionRuntime>> {
        Box::pin(std::future::pending())
    }
}

fn capabilities() -> Value {
    json!({
        "sessions": {
            "supportsMultipleProviderThreadsPerSession": true,
            "supportsModelSwitchInSession": true,
            "supportsProviderSwitchingViaHandoff": true,
            "supportsRuntimeModeSwitchInSession": true,
            "pendingRequestsSurviveRestart": false,
        },
        "threads": {
            "canCreateEmptyThread": true,
            "canReadThreadSnapshot": true,
            "canRollbackThread": true,
            "canForkThread": true,
            "canForkFromTurn": true,
            "canForkWhileSourceRunning": true,
            "canForkFromSubagentThread": true,
            "exposesNativeThreadId": true,
        },
        "turns": {
            "exposesNativeTurnId": true,
            "emitsTurnStarted": true,
            "emitsTurnCompleted": true,
            "supportsInterrupt": true,
            "supportsNativeResume": true,
            "supportsActiveSteering": true,
            "activeSteeringDuringCompaction": true,
            "supportsSteeringByInterruptRestart": true,
            "supportsQueuedMessages": true,
            "terminalStatusQuality": "strong",
        },
        "streaming": {
            "streamsAssistantText": true,
            "streamsReasoning": true,
            "streamsToolOutput": true,
            "streamsPlanText": true,
            "emitsMessageCompleted": true,
        },
        "tools": {
            "exposesToolItemIds": true,
            "emitsToolStarted": true,
            "emitsToolCompleted": true,
            "emitsToolOutput": true,
            "supportsMcpTools": true,
            "supportsDynamicToolCallbacks": true,
        },
        "approvals": {
            "supportsCommandApproval": true,
            "supportsFileReadApproval": true,
            "supportsFileChangeApproval": true,
            "supportsApplyPatchApproval": true,
            "approvalsHaveNativeRequestIds": true,
            "approvalCallbacksAreLiveOnly": true,
            "approvalsCanOriginateFromSubagents": true,
        },
        "planning": {
            "emitsPlanUpdated": true,
            "emitsTodoList": true,
            "emitsProposedPlan": true,
            "supportsStructuredQuestions": true,
            "planDeltasHaveItemIds": true,
        },
        "subagents": {
            "supportsSubagents": true,
            "exposesSubagentThreadIds": true,
            "emitsSubagentLifecycle": true,
            "canWaitForSubagents": true,
            "canCloseSubagents": true,
            "canForkSubagentThread": true,
        },
        "context": {
            "acceptsSystemContext": true,
            "acceptsDeveloperContext": true,
            "acceptsSyntheticUserContext": true,
            "canGenerateSummaries": true,
            "canConsumeHandoffSummaries": true,
            "supportsDeltaHandoff": true,
            "supportsFullThreadHandoff": true,
            "maxRecommendedHandoffChars": null,
        },
        "checkpointing": {
            "appCanCheckpointFilesystem": true,
            "supportsNestedCheckpointScopes": true,
            "providerCanRollbackConversation": true,
            "providerRollbackReturnsSnapshot": true,
            "providerCanReadConversationSnapshot": true,
        },
        "identity": {
            "nativeThreadIds": "strong",
            "nativeTurnIds": "strong",
            "nativeItemIds": "strong",
            "nativeRequestIds": "strong",
        },
        "runtimePolicy": { "enforcement": "native" },
    })
}

pub(crate) fn codex_provider() -> Value {
    json!({
        "instanceId": "codex",
        "driver": "codex",
        "displayName": "Codex",
        "enabled": true,
        "installed": true,
        "version": "1.0.0",
        "status": "ready",
        "auth": { "status": "authenticated" },
        "checkedAt": AT,
        "models": [
            {
                "slug": "gpt-5.4",
                "name": "GPT-5.4",
                "isCustom": false,
                "capabilities": { "optionDescriptors": [{
                    "id": "reasoningEffort",
                    "label": "Reasoning",
                    "type": "select",
                    "options": [
                        { "id": "low", "label": "Low" },
                        { "id": "high", "label": "High", "isDefault": true },
                    ],
                }] },
            },
            { "slug": "gpt-old", "name": "gpt-old", "isCustom": false, "isLegacy": true,
              "capabilities": null },
        ],
        "slashCommands": [],
        "skills": [],
    })
}

struct Providers(Mutex<Vec<Value>>);

impl OrchestratorMcpProviders for Providers {
    fn get_providers(&self) -> BoxFuture<'_, Vec<Value>> {
        let providers = self.0.lock().unwrap().clone();
        Box::pin(async { providers })
    }

    fn refresh_instance<'a>(&'a self, _instance_id: &'a str) -> BoxFuture<'a, Vec<Value>> {
        self.get_providers()
    }

    fn refresh_workspace_snapshot<'a>(
        &'a self,
        _instance_id: &'a str,
        _cwd: &'a str,
        _scan_cwd: &'a str,
    ) -> BoxFuture<'a, Option<Vec<Value>>> {
        let providers = self.0.lock().unwrap().clone();
        Box::pin(async { Some(providers) })
    }
}

struct Projects;

impl OrchestratorMcpProjects for Projects {
    fn get_by_id<'a>(
        &'a self,
        project_id: &'a str,
    ) -> BoxFuture<'a, std::result::Result<Option<Project>, String>> {
        let project = (project_id == PROJECT).then(project);
        Box::pin(async { Ok(project) })
    }

    fn workspace_scan_directory<'a>(&'a self, cwd: &'a str) -> BoxFuture<'a, String> {
        let cwd = cwd.to_owned();
        Box::pin(async { cwd })
    }
}

fn project() -> Project {
    Project {
        id: PROJECT.to_owned(),
        title: "Project".to_owned(),
        workspace_root: "/nonexistent".to_owned(),
        repository_identity: None,
        favicon_path: None,
        default_model_selection: Some(json!({ "instanceId": "codex", "model": "gpt-5.4" })),
        default_thread_env_mode: None,
        auto_pull: false,
        project_icon: None,
        scripts: Vec::new(),
        tracked_folders: Vec::new(),
        pinned_at: None,
        archived_at: None,
        created_at: AT.to_owned(),
        updated_at: AT.to_owned(),
        deleted_at: None,
    }
}

struct NoAcknowledgement;

impl AcknowledgeTaskRead for NoAcknowledgement {
    fn acknowledge<'a>(
        &'a self,
        _scope: &'a McpInvocationScope,
        task_id: &'a str,
    ) -> BoxFuture<'a, Result<()>> {
        panic!("no task is expected to be read: {task_id}")
    }
}

pub(crate) struct World {
    pub(crate) runtime: OrchestrationRuntime,
    pub(crate) service: OrchestratorMcpService,
}

impl World {
    pub(crate) async fn with_providers(providers: Vec<Value>) -> Self {
        let mut world = Self::new().await;
        world.service.providers = Arc::new(Providers(Mutex::new(providers)));
        world
    }

    pub(crate) async fn new() -> Self {
        let clock = Arc::new(RuntimeClock(Arc::new(|| AT_MS)));
        let stores =
            RuntimeStores::open(SqlClient::new(database()), Arc::new(NoHosts), clock, true);
        let host = Arc::new(host::Host {
            workspace_root: "/nonexistent".to_owned(),
        });
        let ports = host.ports(Arc::new(SilentAdapter), ProviderContinuationRequests::new());
        let runtime = layer(stores, ports).await.unwrap();
        let command_id = "command:project".to_owned();
        let event = json!({
            "eventId": "event:project",
            "aggregateKind": "project",
            "aggregateId": PROJECT,
            "occurredAt": AT,
            "commandId": command_id,
            "causationEventId": null,
            "correlationId": null,
            "metadata": {},
            "type": "project.created",
            "payload": {
                "projectId": PROJECT,
                "title": "Project",
                "workspaceRoot": "/nonexistent",
                "defaultModelSelection": null,
                "scripts": [],
                "createdAt": AT,
                "updatedAt": AT,
            },
        });
        runtime
            .stores
            .event_sink
            .commit_project_command(CommitProjectCommandInput {
                command_id,
                project_id: PROJECT.to_owned(),
                command_type: "project.created".to_owned(),
                accepted_at: AT.to_owned(),
                event,
            })
            .await
            .unwrap();
        let service = OrchestratorMcpService {
            threads: runtime.threads.management(),
            projects: Arc::new(Projects),
            adapters: provider_adapter_registry::single(Arc::new(SilentAdapter)),
            providers: Arc::new(Providers(Mutex::new(vec![codex_provider()]))),
            settings: host,
            hosts: Arc::clone(&runtime.stores.change_request_hosts),
            now_ms: Arc::new(|| AT_MS),
            shell_reads: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        };
        Self { runtime, service }
    }

    pub(crate) async fn dispatch(&self, command: Value) {
        let threads = self.service.threads.clone();
        threads.dispatch(&command).await.unwrap();
    }

    pub(crate) async fn thread(&self, id: &str, title: &str, runtime_mode: &str) {
        self.dispatch(json!({
            "type": "thread.create",
            "createdBy": "user",
            "creationSource": "web",
            "commandId": format!("create:{id}"),
            "threadId": id,
            "projectId": PROJECT,
            "title": title,
            "modelSelection": { "instanceId": "codex", "model": "gpt-5.4" },
            "runtimeMode": runtime_mode,
            "interactionMode": "default",
            "branch": null,
            "worktreePath": null,
        }))
        .await;
    }

    /// A run that stays active, since no worker opens its session.
    pub(crate) async fn start_run(&self, thread_id: &str, text: &str) {
        self.dispatch(json!({
            "type": "message.dispatch",
            "createdBy": "user",
            "creationSource": "web",
            "commandId": format!("start:{thread_id}"),
            "threadId": thread_id,
            "messageId": format!("message:{thread_id}"),
            "text": text,
            "attachments": [],
            "dispatchMode": { "type": "start_immediately" },
        }))
        .await;
    }
}

pub(crate) fn scope(thread_id: Option<&str>) -> McpInvocationScope {
    McpInvocationScope {
        environment_id: "environment-1".to_owned(),
        capabilities: HashSet::from([McpCapability::Orchestration]),
        issued_at: 0.0,
        request_namespace: "session 1".to_owned(),
        thread: thread_id.map(|thread_id| McpThreadCaller {
            thread_id: thread_id.to_owned(),
            provider_session_id: "session 1".to_owned(),
            provider_instance_id: "codex".to_owned(),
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

/// A client from outside that was approved for full access.
fn outside_client() -> McpInvocationScope {
    McpInvocationScope {
        client: Some(McpClientCaller {
            session_id: "client".to_owned(),
            label: "Client".to_owned(),
            access: AuthMcpClientAccess::FullAccess,
            linked: false,
            link_expires_at: None,
            narrowed_to: None,
            sender_thread: None,
            hosted_app_url: None,
        }),
        ..scope(None)
    }
}

fn arguments(value: Value) -> Arguments {
    value.as_object().unwrap().clone()
}

fn failed(result: Result<Value>) -> (String, String) {
    match result {
        Err(OrchestratorMcpError::Failure(failure)) => (failure.code.to_owned(), failure.message),
        other => panic!("expected a failure, got {other:?}"),
    }
}

fn parent_thread() -> Value {
    json!({
        "id": "parent",
        "projectId": PROJECT,
        "modelSelection": {
            "instanceId": "codex",
            "model": "gpt-5.4",
            "options": [{ "id": "reasoningEffort", "value": "low" }, { "id": "gone", "value": true }],
        },
    })
}

async fn resolved(world: &World, providers: &[Value], target: Value) -> Result<Value> {
    let parent = parent_thread();
    let target = inputs::target(&target).unwrap();
    let input = ResolveTarget {
        parent_thread: &parent,
        project_id: None,
        target: Some(&target),
        providers,
        skip_project_enablement_filter: false,
        skip_advertised_model_check: false,
    };
    let resolved = world.service.resolve_target(input).await;
    resolved.map(|resolved| resolved.model_selection)
}

#[tokio::test]
async fn a_target_inherits_the_known_options_and_takes_the_given_ones() {
    let world = World::new().await;
    let providers = [codex_provider()];
    let inherited = resolved(&world, &providers, json!({})).await.unwrap();
    assert_eq!(
        inherited,
        json!({
            "instanceId": "codex",
            "model": "gpt-5.4",
            "options": [{ "id": "reasoningEffort", "value": "low" }],
        })
    );
    let given = json!({ "driverKind": "codex", "options": { "reasoningEffort": "high" } });
    assert_eq!(
        resolved(&world, &providers, given).await.unwrap()["options"],
        json!([{ "id": "reasoningEffort", "value": "high" }])
    );
    let cleared = resolved(&world, &providers, json!({ "options": [] })).await;
    assert_eq!(cleared.unwrap()["options"], json!([]));
    let other = resolved(&world, &providers, json!({ "model": "gpt-old" })).await;
    assert_eq!(
        other.unwrap(),
        json!({ "instanceId": "codex", "model": "gpt-old" })
    );
}

#[tokio::test]
async fn a_target_that_cannot_run_is_refused_with_the_reason() {
    let world = World::new().await;
    let providers = [codex_provider()];
    let refused = |target: Value| resolved(&world, &providers, target);
    assert_eq!(
        failed(refused(json!({ "providerInstanceId": "nope" })).await),
        (
            "provider_unavailable".to_owned(),
            "Provider instance nope is not registered.".to_owned()
        )
    );
    assert_eq!(
        failed(refused(json!({ "providerInstanceId": "codex", "driverKind": "grok" })).await).1,
        "Provider instance codex uses driver codex, not grok."
    );
    assert_eq!(
        failed(refused(json!({ "driverKind": "grok" })).await).1,
        "No V2 provider adapter is registered for driver grok."
    );
    assert_eq!(
        failed(refused(json!({ "model": "x/gpt-9" })).await),
        (
            "model_unavailable".to_owned(),
            "Model x/gpt-9 is not advertised by provider codex. Advertised models: gpt-5.4, gpt-old."
                .to_owned()
        )
    );
    assert_eq!(
        failed(refused(json!({ "options": { "reasoningEffort": "max" } })).await).1,
        "Model gpt-5.4 on provider codex rejected options: Option reasoningEffort must be one of: low, high."
    );
    let mut down = codex_provider();
    down["installed"] = json!(false);
    down["auth"] = json!({ "status": "unauthenticated" });
    assert_eq!(
        failed(resolved(&world, &[down], json!({})).await).1,
        "Provider codex cannot run a child task: Provider executable is not installed. Provider is not authenticated."
    );
}

#[test]
fn a_model_is_not_refused_while_its_agent_is_still_asked_for_its_models() {
    let mut provider = codex_provider();
    assert!(require_advertised_model(&provider, "x/gpt-9").is_err());

    provider["message"] = json!(CHECKING_AGENT);
    assert_eq!(
        require_advertised_model(&provider, "x/gpt-9").ok(),
        Some(())
    );
}

#[tokio::test]
async fn capabilities_name_the_callers_model_and_each_providers_current_models() {
    let world = World::new().await;
    world.thread("parent", "Parent", "auto").await;
    let answer = world
        .service
        .capabilities(&scope(Some("parent")), CapabilitiesInput::default())
        .await
        .unwrap();
    assert_eq!(answer["parentThreadId"], "parent");
    assert_eq!(answer["runtimeMode"], "auto");
    assert_eq!(answer["inheritedOptions"], json!([]));
    assert_eq!(
        answer["providers"],
        json!([{
            "providerInstanceId": "codex",
            "driverKind": "codex",
            "displayName": "Codex",
            "models": [{
                "id": "gpt-5.4",
                "options": [{ "id": "reasoningEffort", "values": ["low", "high"], "default": "high" }],
            }],
            "omittedModels": 1,
            "canRunChildTask": true,
            "canRunCrossProviderChildTask": true,
            "constraints": [],
        }])
    );
    let outside = world
        .service
        .capabilities(&scope(None), CapabilitiesInput::default())
        .await
        .unwrap();
    assert_eq!(outside["parentThreadId"], Value::Null);
    assert_eq!(outside["inheritedModel"], Value::Null);
}

#[tokio::test]
async fn a_thread_list_filters_pages_and_names_its_project() {
    let world = World::new().await;
    world.thread("parent", "Parent", "full-access").await;
    world
        .thread("second", "Fix the Flaky test", "full-access")
        .await;
    let list = async |value: Value| {
        let input = ThreadListInput::decode(&arguments(value)).unwrap();
        world
            .service
            .list_threads(&scope(Some("parent")), input)
            .await
    };
    let found = list(json!({ "titleContains": "flaky", "statuses": [] }))
        .await
        .unwrap();
    assert_eq!(found["projectId"], PROJECT);
    assert_eq!(found["currentThreadId"], "parent");
    assert_eq!(found["total"], 1);
    assert_eq!(found["threads"][0]["threadId"], "second");
    assert_eq!(found["threads"][0]["status"], "idle");
    let page = list(json!({ "limit": 1 })).await.unwrap();
    assert_eq!(
        (page["total"].as_u64(), page["nextCursor"].as_u64()),
        (Some(2), Some(1))
    );
    let live = list(json!({ "statuses": ["running"] })).await.unwrap();
    assert_eq!(live["total"], 0);
    assert_eq!(
        failed(list(json!({ "projectId": "missing" })).await),
        (
            "invalid_request".to_owned(),
            "Project missing was not found.".to_owned()
        )
    );
    let outside = world
        .service
        .list_threads(&scope(None), ThreadListInput::default())
        .await;
    assert_eq!(failed(outside).0, "target_required");
}

#[tokio::test]
async fn a_status_filtered_list_builds_only_the_page_shells() {
    let world = World::new().await;
    for index in 0..15 {
        world
            .thread(
                &format!("idle-{index}"),
                &format!("Idle {index}"),
                "full-access",
            )
            .await;
    }
    world
        .service
        .shell_reads
        .store(0, std::sync::atomic::Ordering::Relaxed);
    let input = ThreadListInput::decode(&arguments(json!({
        "allProjects": true,
        "statuses": ["idle"],
        "limit": 5,
    })))
    .unwrap();
    let page = world
        .service
        .list_threads(&scope(None), input)
        .await
        .unwrap();
    assert_eq!(page["total"], 15);
    assert_eq!(page["threads"].as_array().unwrap().len(), 5);
    assert_eq!(page["nextCursor"], 5);
    assert_eq!(
        world
            .service
            .shell_reads
            .load(std::sync::atomic::Ordering::Relaxed),
        5
    );
}

#[tokio::test]
async fn an_id_that_names_no_thread_is_answered_with_the_one_meant() {
    let world = World::new().await;
    world.thread("mcp:abc", "Made", "full-access").await;
    let read = |thread_id: &str| {
        let input = ThreadReadInput {
            thread_id: thread_id.to_owned(),
            ..ThreadReadInput::default()
        };
        let world = &world;
        async move {
            let scope = scope(None);
            world
                .service
                .read_thread(&scope, input, &NoAcknowledgement)
                .await
        }
    };
    assert_eq!(
        failed(read("abc").await),
        (
            "thread_not_found".to_owned(),
            "Thread abc is no longer available. Did you mean `mcp:abc`? Thread ids belong to one environment: for a thread on a linked one, find it with `t3_environment_links` and pass its `environmentId` to a tool that takes one."
                .to_owned()
        )
    );
}

#[tokio::test]
async fn a_read_shows_the_thread_and_pages_its_messages() {
    let world = World::new().await;
    world.thread("parent", "Parent", "full-access").await;
    world.start_run("parent", "Say 👋 to everyone").await;
    let read = async |value: Value| {
        let input = ThreadReadInput::decode(&arguments(value)).unwrap();
        let scope = scope(None);
        world
            .service
            .read_thread(&scope, input, &NoAcknowledgement)
            .await
            .unwrap()
    };
    let full = read(json!({ "threadId": "parent" })).await;
    assert_eq!(full["thread"]["runCount"], 1);
    assert_eq!(full["thread"]["itemCount"], 1);
    assert_eq!(full["recentRuns"].as_array().unwrap().len(), 1);
    assert_eq!(full["items"][0]["text"], "Say 👋 to everyone");
    assert_eq!(full["items"][0]["createdBy"], "user");
    assert_eq!(full["items"][0]["textTruncated"], false);
    assert_eq!(full["hasMore"], false);
    // A cut inside the emoji moves before it.
    let cut = read(json!({ "threadId": "parent", "maxCharsPerItem": 5 })).await;
    assert_eq!(cut["items"][0]["text"], "Say ");
    assert_eq!(cut["items"][0]["nextTextOffset"], 4);
    let item_id = cut["items"][0]["itemId"].clone();
    let rest = read(json!({ "threadId": "parent", "itemId": item_id, "textOffset": 4 })).await;
    assert_eq!(rest["items"][0]["text"], "👋 to everyone");
}

#[tokio::test]
async fn a_long_read_stays_within_the_result_budget() {
    let world = World::new().await;
    world.thread("parent", "Parent", "full-access").await;
    world.start_run("parent", &"x".repeat(60_000)).await;
    let input = ThreadReadInput::decode(&arguments(
        json!({ "threadId": "parent", "maxCharsPerItem": 20_000 }),
    ))
    .unwrap();
    let read = world
        .service
        .read_thread(&scope(None), input.clone(), &NoAcknowledgement)
        .await
        .unwrap();
    assert_eq!(read["items"][0]["nextTextOffset"], 20_000);
    assert!(serde_json::to_string(&read).unwrap().len() <= 30_000);
}

#[tokio::test]
async fn a_send_is_checked_before_it_writes() {
    let world = World::new().await;
    world.thread("parent", "Parent", "auto-accept-edits").await;
    world.thread("other", "Other", "full-access").await;
    let send = |thread_id: &str| ThreadSendInput {
        thread_id: thread_id.to_owned(),
        message: "Go".to_owned(),
        client_request_id: Some("one".to_owned()),
        ..ThreadSendInput::default()
    };
    let caller = scope(Some("parent"));
    let idle = world.service.send_to_thread(&caller, send("other")).await;
    assert_eq!(failed(idle).0, "parent_not_active");
    world.start_run("parent", "Hi").await;
    let above = world.service.send_to_thread(&caller, send("other")).await;
    assert_eq!(
        failed(above),
        (
            "runtime_mode_escalation_denied".to_owned(),
            "Thread \"other\" runs in full-access/default, above this caller's auto-accept-edits/default limit. For linked calls, this limit is also capped by the link's approved access. This call does not create an approval request. Have the user act directly in the target thread through an authorized client."
                .to_owned()
        )
    );
    let outside = outside_client();
    let sent = world
        .service
        .send_to_thread(&outside, send("other"))
        .await
        .unwrap();
    assert_eq!(sent["delivery"], "started");
    assert_eq!(sent["messageId"], "message:mcp:session%201:thread-send:one");
    let again = world
        .service
        .send_to_thread(&outside, send("other"))
        .await
        .unwrap();
    assert_eq!(again["runId"], sent["runId"]);
}

#[tokio::test]
async fn a_send_refuses_a_different_message_under_a_used_client_request_id() {
    let world = World::new().await;
    world.thread("other", "Other", "full-access").await;
    let outside = outside_client();
    let send = |message: &str| ThreadSendInput {
        thread_id: "other".to_owned(),
        message: message.to_owned(),
        client_request_id: Some("k1".to_owned()),
        ..ThreadSendInput::default()
    };
    let first = world
        .service
        .send_to_thread(&outside, send("Message A"))
        .await
        .unwrap();
    let retry = world
        .service
        .send_to_thread(&outside, send("Message A"))
        .await
        .unwrap();
    assert_eq!(retry["runId"], first["runId"]);
    assert_eq!(retry["messageId"], first["messageId"]);

    let reused = world
        .service
        .send_to_thread(&outside, send("Message B"))
        .await;
    let (code, detail) = failed(reused);
    assert_eq!(code, "invalid_request");
    assert!(detail.contains("already used for a different message"));
}

#[tokio::test]
async fn a_wait_ends_at_once_for_an_idle_thread_and_an_interrupt_finds_no_run() {
    let world = World::new().await;
    world.thread("other", "Other", "full-access").await;
    let caller = outside_client();
    let waited = world
        .service
        .wait_for_thread(
            &caller,
            ThreadWaitInput {
                thread_id: "other".to_owned(),
                ..ThreadWaitInput::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        waited,
        json!({ "threadId": "other", "runId": null, "status": "idle", "timedOut": false })
    );
    let interrupt = |stop| ThreadInterruptInput {
        thread_id: "other".to_owned(),
        stop,
        ..ThreadInterruptInput::default()
    };
    let none = json!({ "threadId": "other", "runId": null, "status": "no_active_run" });
    let interrupted = world
        .service
        .interrupt_thread(&caller, interrupt(None))
        .await;
    assert_eq!(interrupted.unwrap(), none);
    let stopped = world
        .service
        .interrupt_thread(&caller, interrupt(Some(true)))
        .await;
    assert_eq!(stopped.unwrap(), none);
}

#[tokio::test]
async fn threads_are_created_once_under_the_callers_run() {
    let world = World::new().await;
    world.thread("parent", "Parent", "auto").await;
    let input = || {
        CreateThreadsInput::decode(&arguments(json!({
            "threads": [{ "prompt": "Look around" }, { "title": "Empty" }],
            "clientRequestId": "batch",
        })))
        .unwrap()
    };
    let caller = scope(Some("parent"));
    let early = world.service.create_threads(&caller, input()).await;
    assert_eq!(failed(early).0, "parent_not_active");
    world.start_run("parent", "Hi").await;
    let made = world
        .service
        .create_threads(&caller, input())
        .await
        .unwrap();
    let first = &made["threads"][0];
    assert_eq!(first["threadId"], "thread:mcp:session%201:batch:0");
    assert_eq!(first["title"], "Look around");
    assert_eq!(first["createdBy"], "agent");
    assert!(first["runId"].is_string());
    assert_eq!(made["threads"][1]["status"], "idle");
    assert_eq!(made["threads"][1]["title"], "Empty");
    let again = world
        .service
        .create_threads(&caller, input())
        .await
        .unwrap();
    assert_eq!(again["threads"][0]["threadId"], first["threadId"]);
    assert_eq!(again["threads"][0]["runId"], first["runId"]);
    let escalating = CreateThreadsInput::decode(&arguments(json!({
        "threads": [{ "runtimeMode": "full-access" }],
    })))
    .unwrap();
    let refused = world.service.create_threads(&caller, escalating).await;
    assert_eq!(failed(refused).0, "runtime_mode_escalation_denied");
}

#[tokio::test]
async fn a_cancelled_batch_ends_the_thread_it_is_making_and_starts_no_other() {
    let world = World::new().await;
    world.thread("parent", "Parent", "auto").await;
    world.start_run("parent", "Hi").await;
    let input = CreateThreadsInput::decode(&arguments(json!({
        "threads": [{ "title": "First" }, { "title": "Second" }],
        "clientRequestId": "batch",
    })))
    .unwrap();
    let caller = scope(Some("parent"));
    let tasks = tokio::runtime::Handle::current().metrics();
    let before = tasks.num_alive_tasks();
    let threads = &world.service.threads;
    {
        let mut call = std::pin::pin!(world.service.create_threads(&caller, input));
        while !threads
            .has_receipt("command:mcp:session%201:create-thread:batch:0")
            .await
        {
            assert!(futures::poll!(call.as_mut()).is_pending());
            tokio::task::yield_now().await;
        }
    }
    let ended = async {
        while tasks.num_alive_tasks() > before {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(30), ended)
        .await
        .unwrap();
    let shell = async |index: u8| {
        let id = format!("thread:mcp:session%201:batch:{index}");
        threads.get_thread_shell(&id).await.unwrap()
    };
    assert!(shell(0).await.is_some());
    assert!(shell(1).await.is_none());
}

#[test]
fn inputs_the_schema_refuses_are_left_to_node() {
    let refused = |value: Value| ThreadSendInput::decode(&arguments(value)).is_none();
    assert!(refused(json!({ "threadId": " ", "message": "Go" })));
    assert!(refused(
        json!({ "threadId": "t", "message": "Go", "mode": "now" })
    ));
    assert!(refused(
        json!({ "threadId": "t", "message": "Go", "clientRequestId": null })
    ));
    let limit = ThreadListInput::decode(&arguments(json!({ "limit": 500 }))).unwrap();
    assert_eq!(limit.limit, Some(100));
    assert!(ThreadListInput::decode(&arguments(json!({ "limit": 0 }))).is_none());
    assert!(CreateThreadsInput::decode(&arguments(json!({ "threads": [] }))).is_none());
}
