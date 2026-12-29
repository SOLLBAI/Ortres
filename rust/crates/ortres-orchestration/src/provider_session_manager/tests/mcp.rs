//! MCP credentials, and what agents may use through them.

use std::collections::HashSet;
use std::sync::Mutex;

use futures::future::BoxFuture;
use ortres_provider::provider_core::server_id_allocator::{allocate, derive};
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2ResumeThreadInput, ProviderAdapterV2SessionRuntime,
};
use ortres_provider::server_mcp_session::McpProviderSessionConfig;
use ortres_shared::server_settings::ServerSettings;

use super::super::test_fixture::*;
use super::detaching::pending_runtime_request;
use super::*;
use crate::provider_commit_batch::BoxError;
use crate::run_execution_service::RunExecutionServerSettings;

const BASE: [&str; 4] = ["orchestration", "worktree", "pull-requests", "issues"];

fn names<const N: usize>(names: [&str; N]) -> HashSet<String> {
    names.map(str::to_owned).into()
}

fn token(config: &McpProviderSessionConfig) -> &str {
    config.authorization_header.strip_prefix("Bearer ").unwrap()
}

fn has(config: &McpProviderSessionConfig, capability: &str) -> bool {
    config.capabilities.as_ref().unwrap().contains(capability)
}

impl World {
    /// `McpSessionRegistry.resolve`
    async fn resolve(&self, token: &str) -> Option<ResolvedMcpCredential> {
        self.mcp_registry.resolve(token).await
    }

    /// The configuration that the last open found.
    fn last_mcp_config(&self) -> McpProviderSessionConfig {
        self.provider.mcp_configs().pop().unwrap().unwrap()
    }
}

#[tokio::test]
async fn issues_mcp_credentials_before_opening_and_revokes_them_on_close() {
    let world = LayerTest {
        idle_timeout_ms: Some(1_000),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-provider-session-manager-mcp";
    let session = world.create_thread(thread_id).await;
    world.open(thread_id, &session).await;

    let captured = world.provider.mcp_configs()[0].clone().unwrap();
    assert_eq!(captured.thread_id, thread_id);
    assert_eq!(captured.provider_instance_id, INSTANCE);
    assert_eq!(captured.endpoint, "http://127.0.0.1:43123/mcp");
    let resolved = world.resolve(token(&captured)).await.unwrap();
    assert_eq!(resolved.thread_id, thread_id);
    assert_eq!(
        resolved.capabilities,
        names([
            "preview",
            "orchestration",
            "worktree",
            "pull-requests",
            "issues"
        ])
    );
    let has_pending_wake = captured.has_pending_wake.clone().unwrap();
    assert!(!has_pending_wake().await);

    world.close(&session).await.unwrap();
    assert!(world.mcp_sessions.read(thread_id).is_none());
    assert_eq!(world.resolve(token(&captured)).await, None);
}

async fn marks_mcp_credentials_of_delegated_children(delegated_by: Option<&str>, subagent: bool) {
    let world = LayerTest {
        idle_timeout_ms: Some(1_000),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-provider-session-manager-mcp-lineage";
    let created = ThreadCreated {
        delegated_by,
        ..ThreadCreated::default()
    };
    world
        .write(vec![world.thread_created(thread_id, &created)])
        .await;
    let session = allocate::provider_session(INSTANCE, thread_id);
    world.open(thread_id, &session).await;
    let config = world.last_mcp_config();
    let resolved = world.resolve(token(&config)).await.unwrap();
    assert_eq!(resolved.subagent, subagent);
    world.close(&session).await.unwrap();
}

#[tokio::test]
async fn marks_mcp_credentials_of_delegated_children_null() {
    marks_mcp_credentials_of_delegated_children(None, false).await;
}

#[tokio::test]
async fn marks_mcp_credentials_of_delegated_children_subagent() {
    let parent = "thread-provider-session-manager-mcp-parent";
    marks_mcp_credentials_of_delegated_children(Some(parent), true).await;
}

#[tokio::test]
async fn withholds_the_preview_capability_when_agent_browser_access_is_off() {
    let settings = json!({ "enableAgentBrowserAccess": false });
    let world = LayerTest {
        idle_timeout_ms: Some(1_000),
        server_settings: Some(FakeServerSettings::new(&settings)),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-provider-session-manager-no-browser";
    let session = world.create_thread(thread_id).await;
    world.open(thread_id, &session).await;
    let captured = world.provider.mcp_configs()[0].clone().unwrap();
    assert!(!captured.browser_tools_available);
    let resolved = world.resolve(token(&captured)).await.unwrap();
    assert_eq!(resolved.capabilities, names(BASE));
    world.close(&session).await.unwrap();
}

#[tokio::test]
async fn withholds_the_preview_capability_on_a_server_without_a_browser() {
    let settings = json!({ "enableAgentBrowserAccess": true });
    let world = LayerTest {
        idle_timeout_ms: Some(1_000),
        server_settings: Some(FakeServerSettings::new(&settings)),
        without_browser: true,
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-provider-session-manager-server-without-browser";
    let session = world.create_thread(thread_id).await;
    world.open(thread_id, &session).await;
    let captured = world.provider.mcp_configs()[0].clone().unwrap();
    assert!(!captured.browser_tools_available);
    let resolved = world.resolve(token(&captured)).await.unwrap();
    assert_eq!(resolved.capabilities, names(BASE));
    world.close(&session).await.unwrap();
}

#[tokio::test]
async fn issues_a_gateway_credential_only_for_instances_linked_to_an_enabled_inference_server() {
    let open_with = |enabled: bool| async move {
        let settings = json!({
            "inferenceServers": {
                "rtx": { "baseUrl": "http://localhost:8888/v1", "apiKey": "", "enabled": enabled },
            },
            "providerInstances": { INSTANCE: { "driver": DRIVER, "inferenceServerId": "rtx" } },
        });
        let world = LayerTest {
            idle_timeout_ms: Some(1_000),
            server_settings: Some(FakeServerSettings::new(&settings)),
            ..LayerTest::default()
        }
        .build();
        let thread_id = "thread-provider-session-manager-inference";
        let session = world.create_thread(thread_id).await;
        world.open(thread_id, &session).await;
        world.close(&session).await.unwrap();
        world.provider.mcp_configs()[0].clone().unwrap()
    };
    let linked = open_with(true).await.inference_gateway.unwrap();
    assert_eq!(linked.server_id, "rtx");
    assert!(linked.base_url.ends_with("/inference/rtx/v1"));
    assert!(open_with(false).await.inference_gateway.is_none());
}

/// The token of the thread's gateway credential, and the server id and URL it routes to.
async fn route_of(world: &World, thread_id: &str) -> Option<(String, String, String)> {
    let gateway = world.mcp_sessions.read(thread_id)?.inference_gateway?;
    let caller = world.mcp_registry.resolve_inference(&gateway.token).await;
    let caller = caller.unwrap();
    let url = caller.pinned["baseUrl"].as_str().unwrap().to_owned();
    Some((gateway.token, caller.server_id, url))
}

#[tokio::test]
async fn keeps_a_sessions_gateway_routing_and_gives_new_sessions_the_current_link() {
    let server = |base_url: &str, enabled: bool| json!({ "baseUrl": base_url, "apiKey": "", "enabled": enabled });
    let link_to =
        |server_id: &str| json!({ INSTANCE: { "driver": DRIVER, "inferenceServerId": server_id } });
    let servers =
        |spark: Value| json!({ "rtx": server("http://rtx.test/v1", true), "spark1": spark });
    let settings = FakeServerSettings::new(&json!({
        "inferenceServers": servers(server("http://spark.test/v1", true)),
        "providerInstances": link_to("rtx"),
    }));
    let world = LayerTest {
        idle_timeout_ms: Some(1_000),
        server_settings: Some(Arc::clone(&settings)),
        ..LayerTest::default()
    }
    .build();
    let url_of = async |thread_id: &str| route_of(&world, thread_id).await.map(|route| route.2);

    let first = "thread-pinned-first";
    let first_session = world.create_thread(first).await;
    world.open(first, &first_session).await;
    let pinned = route_of(&world, first).await.unwrap();
    assert_eq!((&*pinned.1, &*pinned.2), ("rtx", "http://rtx.test/v1"));

    settings.update(&json!({ "providerInstances": link_to("spark1") }));
    let second = "thread-pinned-second";
    let second_session = world.create_thread(second).await;
    world.open(second, &second_session).await;
    let (_, server_id, url) = route_of(&world, second).await.unwrap();
    assert_eq!((&*server_id, &*url), ("spark1", "http://spark.test/v1"));
    world.open(first, &first_session).await;
    assert_eq!(route_of(&world, first).await.unwrap(), pinned);

    let moved = "http://spark-moved.test/v1";
    settings.update(&json!({ "inferenceServers": servers(server(moved, true)) }));
    let third = "thread-pinned-third";
    let third_session = world.create_thread(third).await;
    world.open(third, &third_session).await;
    assert_eq!(url_of(third).await.unwrap(), moved);
    assert_eq!(url_of(second).await.unwrap(), "http://spark.test/v1");
    // A thread's next session does not inherit a credential pinned to the old URL.
    let next_session = allocate::provider_session(INSTANCE, second);
    world.open(second, &next_session).await;
    assert_eq!(url_of(second).await.unwrap(), moved);

    settings.update(&json!({ "inferenceServers": servers(server(moved, false)) }));
    let fourth = "thread-pinned-fourth";
    let fourth_session = world.create_thread(fourth).await;
    world.open(fourth, &fourth_session).await;
    assert_eq!(url_of(fourth).await, None);
    assert_eq!(url_of(third).await.unwrap(), moved);
}

/// The input of `runBrowserAccessScenario`; `None` leaves the setting out.
#[derive(Clone, Copy)]
struct BrowserAccessScenario {
    enable_agent_browser_access: bool,
    project_override: bool,
    device_override: Option<bool>,
    enable_agent_device_access: Option<bool>,
    enable_device_support: Option<bool>,
    project_exists: bool,
    delegated_by: Option<&'static str>,
}

impl Default for BrowserAccessScenario {
    fn default() -> Self {
        Self {
            enable_agent_browser_access: false,
            project_override: false,
            device_override: None,
            enable_agent_device_access: None,
            enable_device_support: None,
            project_exists: true,
            delegated_by: None,
        }
    }
}

const PROJECT: &str = "project-provider-session-manager-browser-access";
const PROJECT_THREAD: &str = "thread-provider-session-manager-browser-access";

impl BrowserAccessScenario {
    fn build(self) -> World {
        let mut overrides = json!({ "enableAgentBrowserAccess": self.project_override });
        if let Some(device_override) = self.device_override {
            overrides["enableAgentDeviceAccess"] = json!(device_override);
        }
        let mut settings = json!({
            "enableAgentBrowserAccess": self.enable_agent_browser_access,
            "projectSettingsOverrides": { PROJECT: overrides },
        });
        let optional = [
            ("enableAgentDeviceAccess", self.enable_agent_device_access),
            ("enableDeviceSupport", self.enable_device_support),
        ];
        for (key, value) in optional {
            if let Some(value) = value {
                settings[key] = json!(value);
            }
        }
        LayerTest {
            idle_timeout_ms: Some(1_000),
            server_settings: Some(FakeServerSettings::new(&settings)),
            project_service: Some(Arc::new(FakeProjects {
                project_exists: self.project_exists,
            })),
            ..LayerTest::default()
        }
        .build()
    }

    /// Stores the project's thread, then opens it: the configuration its provider found.
    async fn open(self, world: &World) -> McpProviderSessionConfig {
        let created = ThreadCreated {
            project_id: Some(PROJECT),
            delegated_by: self.delegated_by,
        };
        world
            .write(vec![world.thread_created(PROJECT_THREAD, &created)])
            .await;
        let session = allocate::provider_session(INSTANCE, PROJECT_THREAD);
        world.open(PROJECT_THREAD, &session).await;
        world.last_mcp_config()
    }

    /// `runBrowserAccessScenario`
    async fn run(self) -> McpProviderSessionConfig {
        self.open(&self.build()).await
    }
}

#[tokio::test]
async fn honors_a_project_browser_access_opt_out() {
    let scenario = BrowserAccessScenario {
        enable_agent_browser_access: true,
        project_override: false,
        ..BrowserAccessScenario::default()
    };
    assert!(!scenario.run().await.browser_tools_available);
}

#[tokio::test]
async fn fails_browser_access_closed_for_a_missing_project() {
    let scenario = BrowserAccessScenario {
        enable_agent_browser_access: true,
        project_override: true,
        project_exists: false,
        ..BrowserAccessScenario::default()
    };
    assert!(!scenario.run().await.browser_tools_available);
}

#[tokio::test]
async fn revokes_mcp_credentials_when_release_persistence_fails() {
    let world = LayerTest {
        idle_timeout_ms: Some(1_000),
        sink: Some(SinkHook::FailRelease),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-provider-session-manager-mcp-release-failure";
    let session = world.create_thread(thread_id).await;
    world.open(thread_id, &session).await;
    let captured = world.provider.mcp_configs()[0].clone().unwrap();
    assert!(world.resolve(token(&captured)).await.is_some());

    let close_error = world.close(&session).await.unwrap_err();
    assert_eq!(close_error.tag(), "ProviderSessionCloseError");
    assert!(world.mcp_sessions.read(thread_id).is_none());
    assert_eq!(world.resolve(token(&captured)).await, None);
}

#[tokio::test]
async fn applies_project_device_access_independently_of_browser_access() {
    let scenario = BrowserAccessScenario {
        device_override: Some(true),
        enable_device_support: Some(true),
        ..BrowserAccessScenario::default()
    };
    let enabled = scenario.run().await;
    assert!(has(&enabled, "device"));
    assert!(!enabled.browser_tools_available);
    let denied = BrowserAccessScenario {
        project_exists: false,
        ..scenario
    };
    assert!(!has(&denied.run().await, "device"));
}

#[tokio::test]
async fn withholds_device_tools_while_device_support_is_off() {
    let global = BrowserAccessScenario {
        enable_agent_device_access: Some(true),
        enable_device_support: Some(false),
        ..BrowserAccessScenario::default()
    };
    assert!(
        !has(&global.run().await, "device"),
        "global agent device access granted device tools with device support off"
    );
    let project = BrowserAccessScenario {
        device_override: Some(true),
        enable_device_support: Some(false),
        ..BrowserAccessScenario::default()
    };
    assert!(
        !has(&project.run().await, "device"),
        "project agent device access granted device tools with device support off"
    );
    let missing_project = BrowserAccessScenario {
        project_exists: false,
        ..global
    };
    assert!(
        !has(&missing_project.run().await, "device"),
        "agent device access granted device tools with device support off for a missing project"
    );
}

/// Device instructions reach delegated children only because their own sessions hold `device`.
#[tokio::test]
async fn gives_a_delegated_child_its_projects_device_access() {
    let child = BrowserAccessScenario {
        device_override: Some(true),
        enable_device_support: Some(true),
        delegated_by: Some("thread-provider-session-manager-parent"),
        ..BrowserAccessScenario::default()
    };
    assert!(has(&child.run().await, "device"));
}

fn resume_input(provider_thread: Value) -> ProviderAdapterV2ResumeThreadInput {
    ProviderAdapterV2ResumeThreadInput {
        provider_thread,
        thread_id: None,
        model_selection: None,
        runtime_policy: None,
        imported_native_session: None,
    }
}

/// A session open for `owner`, and another thread that is not attached to it yet.
struct SharedSession {
    world: World,
    runtime: Arc<dyn ProviderAdapterV2SessionRuntime>,
    session: String,
    thread_id: &'static str,
    provider_thread: Value,
}

impl SharedSession {
    async fn open(
        layer: LayerTest,
        owner: &str,
        thread_id: &'static str,
        native_thread_id: &str,
    ) -> Self {
        let world = LayerTest {
            idle_timeout_ms: Some(60_000),
            ..layer
        }
        .build();
        let session = derive::provider_session(INSTANCE);
        let created = [owner, thread_id]
            .map(|thread_id| world.thread_created(thread_id, &ThreadCreated::default()));
        world.write(created.into()).await;
        let runtime = world.open(owner, &session).await;
        let provider_thread = world.provider_thread(thread_id, &session, native_thread_id);
        Self {
            world,
            runtime,
            session,
            thread_id,
            provider_thread,
        }
    }

    fn resume(&self) -> BoxFuture<'static, AdapterResult<Value>> {
        (self.runtime).resume_thread(resume_input(self.provider_thread.clone()))
    }

    async fn detach(&self) {
        self.world.detach_from(&self.session, self.thread_id).await;
    }
}

impl World {
    async fn detach_from(&self, provider_session_id: &str, thread_id: &str) {
        let detached = self.manager.detach(DetachProviderSessionInput {
            provider_session_id: provider_session_id.to_owned(),
            thread_id: thread_id.to_owned(),
            ..DetachProviderSessionInput::default()
        });
        detached.await.unwrap();
    }

    /// `Fiber.interrupt`: returns once the call has cleaned up.
    async fn interrupt<T>(&self, call: tokio::task::JoinHandle<T>) {
        call.abort();
        assert!(call.await.is_err_and(|error| error.is_cancelled()));
        self.manager.manager.owned.settled().await;
    }

    async fn count_attached_events(&self, thread_id: &str) -> i64 {
        let count = "SELECT COUNT(*) FROM orchestration_events
             WHERE stream_id = ?1 AND event_type = 'provider-session.attached'";
        let read = |connection: &rusqlite::Connection| {
            connection.query_row(count, [thread_id], |row| row.get(0))
        };
        self.projections.run(read).await.unwrap()
    }

    fn is_reserved(&self, config: &McpProviderSessionConfig) -> bool {
        let credentials = &self.manager.manager.mcp;
        credentials.is_reserved(&config.thread_id, &config.provider_session_id)
    }
}

#[tokio::test]
async fn keeps_a_thread_attached_when_an_earlier_attach_of_it_is_interrupted() {
    let pause = Arc::new(Pause::default());
    let shared = SharedSession::open(
        LayerTest {
            sink: Some(SinkHook::PauseAttach(Arc::clone(&pause))),
            ..LayerTest::default()
        },
        "thread-provider-session-manager-attach-race-owner",
        "thread-provider-session-manager-attach-race",
        "native-attach-race",
    )
    .await;

    pause.arm();
    let first = tokio::spawn(shared.resume());
    pause.paused.wait().await;
    let second = tokio::spawn(shared.resume());
    settle().await;
    first.abort();
    second.await.unwrap().unwrap();

    let config = shared.world.mcp_sessions.read(shared.thread_id).unwrap();
    let resolved = shared.world.resolve(token(&config)).await.unwrap();
    assert_eq!(resolved.thread_id, shared.thread_id);
}

/// regression: #15571 an interrupted session start did not clean up
#[tokio::test]
async fn keeps_a_replacement_sessions_attachment_when_a_stale_attach_is_interrupted() {
    let pause = Arc::new(Pause::default());
    let shared = SharedSession::open(
        LayerTest {
            sink: Some(SinkHook::PauseAttach(Arc::clone(&pause))),
            ..LayerTest::default()
        },
        "thread-provider-session-manager-stale-attach-owner",
        "thread-provider-session-manager-stale-attach",
        "native-stale-attach",
    )
    .await;
    let (world, thread_id) = (&shared.world, shared.thread_id);

    pause.arm();
    let stale = tokio::spawn(shared.resume());
    pause.paused.wait().await;

    let released = world.manager.release(ReleaseProviderSessionInput {
        provider_session_id: shared.session.clone(),
        reason: ProviderSessionReleaseReason::RuntimeError,
        detail: None,
    });
    released.await.unwrap();
    let replacement = world.open(thread_id, &shared.session).await;
    let config = world.mcp_sessions.read(thread_id).unwrap();

    world.interrupt(stale).await;

    let current = world.mcp_sessions.read(thread_id).unwrap();
    assert_eq!(current.provider_session_id, config.provider_session_id);
    let resolved = world.resolve(token(&config)).await.unwrap();
    assert_eq!(resolved.thread_id, thread_id);
    let attached_before = world.count_attached_events(thread_id).await;
    let resumed = replacement.resume_thread(resume_input(shared.provider_thread.clone()));
    resumed.await.unwrap();
    assert_eq!(
        world.count_attached_events(thread_id).await,
        attached_before
    );
    assert!(attached_before > 0);
}

/// regression: #15571 an interrupted session start did not clean up
#[tokio::test]
async fn revokes_a_reused_credential_after_a_resume_stopped_while_checking_it() {
    let pause = Arc::new(Pause::default());
    let shared = SharedSession::open(
        LayerTest {
            pause_resolve: Some(Arc::clone(&pause)),
            ..LayerTest::default()
        },
        "thread-provider-session-manager-resolve-stop-owner",
        "thread-provider-session-manager-resolve-stop",
        "native-resolve-stop",
    )
    .await;
    let world = &shared.world;
    shared.resume().await.unwrap();
    shared.detach().await;
    let config = world.mcp_sessions.read(shared.thread_id).unwrap();

    pause.arm();
    let stopped = tokio::spawn(shared.resume());
    pause.paused.wait().await;
    assert!(world.is_reserved(&config));
    world.interrupt(stopped).await;
    assert!(!world.is_reserved(&config));

    let released = world.manager.release(ReleaseProviderSessionInput {
        provider_session_id: shared.session.clone(),
        reason: ProviderSessionReleaseReason::ManualShutdown,
        detail: None,
    });
    released.await.unwrap();
    assert_eq!(world.resolve(token(&config)).await, None);
}

#[tokio::test]
async fn duplicate_detach_preserves_replacement_mcp_credentials() {
    let world = LayerTest {
        idle_timeout_ms: Some(1_000),
        capabilities: Some(exclusive_capabilities()),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-provider-session-manager-replacement-mcp";
    let old_session = world.create_thread(thread_id).await;
    let replacement_session = allocate::provider_session(INSTANCE, thread_id);
    world.open(thread_id, &old_session).await;
    world.detach_from(&old_session, thread_id).await;
    world.open(thread_id, &replacement_session).await;

    let replacement = world.last_mcp_config();
    let current = || world.mcp_sessions.read(thread_id).unwrap();
    assert_eq!(
        current().provider_session_id,
        replacement.provider_session_id
    );

    world.detach_from(&old_session, thread_id).await;

    assert_eq!(
        current().provider_session_id,
        replacement.provider_session_id
    );
    let resolved = world.resolve(token(&replacement)).await.unwrap();
    assert_eq!(resolved.thread_id, thread_id);
}

#[tokio::test]
async fn keeps_a_threads_mcp_credential_stable_across_detach_and_re_attach_on_a_shared_session() {
    let world = LayerTest {
        idle_timeout_ms: Some(1_000),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-provider-session-manager-stable-mcp";
    let session = world.create_thread(thread_id).await;
    world.open(thread_id, &session).await;
    let original = world.last_mcp_config();

    let detached = world.manager.detach(DetachProviderSessionInput {
        provider_session_id: session.clone(),
        thread_id: thread_id.to_owned(),
        detail: Some("Workspace changed.".to_owned()),
        revoke_mcp_credential: None,
    });
    detached.await.unwrap();
    let resolved = world.resolve(token(&original)).await;
    assert_eq!(
        resolved.expect("the live process still holds it").thread_id,
        thread_id
    );

    world.open(thread_id, &session).await;
    let current = world.mcp_sessions.read(thread_id).unwrap();
    assert_eq!(current.provider_session_id, original.provider_session_id);
    let resolved = world.resolve(token(&original)).await.unwrap();
    assert_eq!(resolved.thread_id, thread_id);

    world.close(&session).await.unwrap();
    assert_eq!(world.resolve(token(&original)).await, None);
}

#[tokio::test]
async fn protects_a_reused_credential_from_a_predecessor_release_during_open() {
    let during_open = Arc::new(Mutex::new(None::<BoxFuture<'static, _>>));
    let world = LayerTest {
        idle_timeout_ms: Some(1_000),
        before_open: Some(before_open({
            let during_open = Arc::clone(&during_open);
            move |_| {
                let close = during_open.lock().unwrap().take();
                async move {
                    if let Some(close) = close {
                        let closed: ProviderSessionManagerV2Result<()> = close.await;
                        closed.unwrap();
                    }
                }
            }
        })),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-provider-session-manager-open-race";
    let first = world.create_thread(thread_id).await;
    let second = allocate::provider_session(INSTANCE, thread_id);
    world.open(thread_id, &first).await;
    let original = world.last_mcp_config();
    world.detach_from(&first, thread_id).await;

    // ACP and OpenCode consume credentials during openSession; predecessor release must not revoke
    // them before entry publication.
    *during_open.lock().unwrap() = Some(world.close(&first));
    world.open(thread_id, &second).await;
    assert!(!world.manager.is_live(&first));

    let slot = world.mcp_sessions.read(thread_id).unwrap();
    assert_eq!(slot.provider_session_id, original.provider_session_id);
    let resolved = world.resolve(token(&original)).await;
    assert_eq!(resolved.expect("the open reserved it").thread_id, thread_id);
    world.close(&second).await.unwrap();
}

#[tokio::test]
async fn terminal_detach_revokes_the_threads_mcp_credential() {
    let world = LayerTest {
        idle_timeout_ms: Some(1_000),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-provider-session-manager-terminal-detach";
    let session = world.create_thread(thread_id).await;
    world.open(thread_id, &session).await;
    let issued = world.last_mcp_config();
    assert!(world.resolve(token(&issued)).await.is_some());

    let detached = world.manager.detach(DetachProviderSessionInput {
        provider_session_id: session,
        thread_id: thread_id.to_owned(),
        detail: Some("Thread deleted.".to_owned()),
        revoke_mcp_credential: Some(true),
    });
    detached.await.unwrap();
    assert_eq!(world.resolve(token(&issued)).await, None);
    assert!(world.mcp_sessions.read(thread_id).is_none());
}

#[tokio::test]
async fn rejects_a_second_thread_when_the_provider_runtime_is_exclusive_and_reopens_it_when_linked_environments_changes()
 {
    let settings = FakeServerSettings::new(&json!({}));
    let world = LayerTest {
        idle_timeout_ms: Some(1000),
        capabilities: Some(exclusive_capabilities()),
        server_settings: Some(Arc::clone(&settings)),
        ..LayerTest::default()
    }
    .build();
    let first = "thread-provider-session-manager-exclusive-runtime-a";
    let second = "thread-provider-session-manager-exclusive-runtime-b";
    let session = world.create_thread(first).await;
    world.create_thread(second).await;

    world.open(first, &session).await;
    let error = world.opening(second, &session).await.err().unwrap();
    assert_eq!(error.tag(), "ProviderSessionOpenError");
    assert_eq!(world.provider.state().open_count, 1);

    // regression: #26722 an exclusive runtime configures MCP at open, so it reopens.
    settings.update(&json!({ "linkedEnvironmentsEnabled": true }));
    world.open(first, &session).await;
    let state = world.provider.state();
    assert_eq!((state.open_count, state.close_count), (2, 1));
}

/// The rest checks what the TypeScript suite does not.
fn unreadable(what: &str) -> BoxError {
    Arc::new(std::io::Error::other(format!("{what} unreadable")))
}

struct FailingSettings;

impl RunExecutionServerSettings for FailingSettings {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, BoxError>> {
        Box::pin(async { Err(unreadable("settings")) })
    }
}

struct FailingProjects;

impl ProviderSessionProjects for FailingProjects {
    fn get_by_id<'a>(&'a self, _: &'a str) -> BoxFuture<'a, Result<Option<Value>, BoxError>> {
        Box::pin(async { Err(unreadable("projects")) })
    }
}

/// `None` is a team that cannot be read.
struct FakeTeams(Mutex<Option<bool>>);

impl ProviderSessionTeams for FakeTeams {
    fn is_member<'a>(&'a self, _: &'a str, _: &'a str) -> BoxFuture<'a, Result<bool, BoxError>> {
        let member = *self.0.lock().unwrap();
        Box::pin(async move { member.ok_or_else(|| unreadable("team")) })
    }
}

/// Everything an agent can be given, turned on for all projects.
fn everything_on() -> Value {
    json!({
        "enableAgentBrowserAccess": true,
        "enableAgentDeviceAccess": true,
        "enableDeviceSupport": true,
    })
}

impl World {
    fn with_services(mut self, change: impl FnOnce(&mut ProviderSessionManagerV2Services)) -> Self {
        let mut services = self.manager.manager.services.clone();
        change(&mut services);
        let options = ProviderSessionManagerV2LayerOptions {
            idle_timeout_ms: Some(60_000),
            ..ProviderSessionManagerV2LayerOptions::default()
        };
        self.manager = layer_with_options(services, options);
        self
    }

    /// Prepares the thread's credential as an open does; answers it, and whether it is a new one.
    async fn prepare(&self, thread_id: &str) -> (McpProviderSessionConfig, bool) {
        let manager = &self.manager.manager;
        let prepared = manager.prepare_mcp_session(thread_id, INSTANCE).await;
        let config = self.mcp_sessions.read(thread_id).unwrap();
        assert_eq!(
            prepared.mcp_credential_id(),
            Some(&*config.provider_session_id)
        );
        assert!(self.is_reserved(&config));
        let (_, issued) = prepared.give_up();
        assert!(!self.is_reserved(&config));
        (config, issued)
    }

    async fn capabilities(&self, config: &McpProviderSessionConfig) -> HashSet<String> {
        self.resolve(token(config)).await.unwrap().capabilities
    }
}

fn layer_with_settings(settings: &Value) -> LayerTest {
    LayerTest {
        idle_timeout_ms: Some(60_000),
        server_settings: Some(FakeServerSettings::new(settings)),
        ..LayerTest::default()
    }
}

#[tokio::test]
async fn a_failed_lookup_closes_access() {
    let thread_id = "thread-1";
    let world = layer_with_settings(&everything_on()).build();
    world.create_thread(thread_id).await;
    let (open, _) = world.prepare(thread_id).await;
    let mut everything = names(BASE);
    everything.extend(["preview", "device"].map(str::to_owned));
    assert_eq!(world.capabilities(&open).await, everything);
    // No such thread.
    let (closed, _) = world.prepare("thread-2").await;
    assert_eq!(world.capabilities(&closed).await, names(BASE));
    assert!(!closed.browser_tools_available);

    let world = world.with_services(|services| {
        services.server_settings = Some(Arc::new(FailingSettings));
    });
    let (closed, issued) = world.prepare(thread_id).await;
    assert!(issued);
    assert_eq!(world.capabilities(&closed).await, names(BASE));
    assert_eq!(world.resolve(token(&open)).await, None);

    let mut settings = everything_on();
    settings["projectSettingsOverrides"] = json!({ "other": { "enableAgentBrowserAccess": true } });
    let world = layer_with_settings(&settings).build();
    world.create_thread(thread_id).await;
    let world = world.with_services(|services| {
        services.project_service = Some(Arc::new(FailingProjects));
    });
    let (closed, _) = world.prepare(thread_id).await;
    assert_eq!(world.capabilities(&closed).await, names(BASE));
}

/// A thread that cannot be read has no project to compare, so its credential is never reused.
#[tokio::test]
async fn an_unreadable_thread_gets_a_new_credential_each_time() {
    let world = layer_with_settings(&everything_on()).build();
    let (first, _) = world.prepare("no-such-thread").await;
    let (second, issued) = world.prepare("no-such-thread").await;
    assert!(issued);
    assert_ne!(first.provider_session_id, second.provider_session_id);
    assert_eq!(second.project_id, None);
    assert_eq!(world.resolve(token(&first)).await, None);
}

#[tokio::test]
async fn a_setting_turned_off_replaces_the_credential_that_still_allows_it() {
    let settings = FakeServerSettings::new(&everything_on());
    let world = LayerTest {
        server_settings: Some(Arc::clone(&settings)),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-1";
    world.create_thread(thread_id).await;
    let (first, _) = world.prepare(thread_id).await;
    let (same, issued) = world.prepare(thread_id).await;
    assert!(!issued);
    assert_eq!(same.provider_session_id, first.provider_session_id);

    settings.update(&json!({ "enableAgentDeviceAccess": false }));
    let (narrowed, issued) = world.prepare(thread_id).await;
    assert!(issued);
    let mut allowed = names(BASE);
    allowed.insert("preview".to_owned());
    assert_eq!(world.capabilities(&narrowed).await, allowed);
    assert_eq!(world.resolve(token(&first)).await, None);
}

#[tokio::test]
async fn a_delegated_child_gets_no_more_than_its_project_allows() {
    let opted_out = BrowserAccessScenario {
        enable_agent_browser_access: true,
        project_override: false,
        device_override: Some(false),
        enable_agent_device_access: Some(true),
        enable_device_support: Some(true),
        delegated_by: Some("thread-provider-session-manager-parent"),
        ..BrowserAccessScenario::default()
    };
    let world = opted_out.build();
    // The parent works in a project that has not opted out.
    let parent = "thread-provider-session-manager-parent";
    let parent_session = world.create_thread(parent).await;
    world.open(parent, &parent_session).await;
    let parent_config = world.last_mcp_config();
    assert!(has(&parent_config, "device") && has(&parent_config, "preview"));

    let child = opted_out.open(&world).await;
    let resolved = world.resolve(token(&child)).await.unwrap();
    assert!(resolved.subagent);
    assert_eq!(resolved.capabilities, names(BASE));
    assert_eq!(child.project_id.as_deref(), Some(PROJECT));
    assert!(world.resolve(token(&parent_config)).await.is_some());
}

#[tokio::test]
async fn an_unreadable_team_neither_grants_nor_takes_away_membership() {
    let teams = Arc::new(FakeTeams(Mutex::new(None)));
    let world = LayerTest::default().build().with_services(|services| {
        services.team_workspaces = Some(Arc::clone(&teams) as _);
    });
    let thread_id = "thread-1";
    world.create_thread(thread_id).await;
    let is_team_member = || world.manager.manager.mcp.is_team_member(thread_id);
    let (unknown, _) = world.prepare(thread_id).await;
    assert!(!has(&unknown, "team-member") && !is_team_member());

    *teams.0.lock().unwrap() = Some(true);
    let (member, issued) = world.prepare(thread_id).await;
    assert!(issued && has(&member, "team-member") && is_team_member());

    *teams.0.lock().unwrap() = None;
    let (kept, issued) = world.prepare(thread_id).await;
    assert!(!issued && is_team_member());
    assert_eq!(kept.provider_session_id, member.provider_session_id);

    *teams.0.lock().unwrap() = Some(false);
    let (left, issued) = world.prepare(thread_id).await;
    assert!(issued && !has(&left, "team-member") && !is_team_member());
    assert_eq!(world.resolve(token(&member)).await, None);
}

#[tokio::test]
async fn grants_what_the_providers_tools_support() {
    let mut capabilities = codex_capabilities();
    capabilities["tools"]["supportsBackgroundWait"] = json!(true);
    capabilities["tools"]["readsMcpServerInstructions"] = json!(true);
    let world = LayerTest {
        capabilities: Some(capabilities),
        ..LayerTest::default()
    }
    .build();
    world.create_thread("thread-1").await;
    let (config, _) = world.prepare("thread-1").await;
    assert!(has(&config, "background-wait") && has(&config, "server-instructions"));
}

#[tokio::test]
async fn a_pending_wake_is_a_delegated_task_that_has_not_reported() {
    let world = LayerTest::default().build();
    let thread_id = "thread-1";
    world.create_thread(thread_id).await;
    let (config, _) = world.prepare(thread_id).await;
    let has_pending_wake = config.has_pending_wake.unwrap();
    assert!(!has_pending_wake().await);

    let run_id = derive::run(thread_id, 1);
    let task_id = derive::root_node(&derive::run("thread-child", 1));
    let now = world.now();
    let run = json!({
        "id": run_id,
        "threadId": thread_id,
        "ordinal": 1,
        "providerInstanceId": INSTANCE,
        "modelSelection": model_selection(),
        "providerThreadId": null,
        "userMessageId": "message-1",
        "rootNodeId": derive::root_node(&run_id),
        "activeAttemptId": null,
        "status": "completed",
        "requestedAt": now,
        "startedAt": now,
        "completedAt": now,
        "checkpointId": null,
        "contextHandoffId": null,
    });
    let task = json!({
        "id": task_id,
        "threadId": thread_id,
        "runId": run_id,
        "parentNodeId": derive::root_node(&run_id),
        "origin": "app_owned",
        "createdBy": "agent",
        "driver": DRIVER,
        "providerInstanceId": INSTANCE,
        "providerThreadId": null,
        "childThreadId": "thread-child",
        "nativeTaskRef": null,
        "prompt": "Delegated work",
        "title": null,
        "model": null,
        "completionDelivery": { "state": "pending", "observedByRunId": null },
        "status": "running",
        "result": null,
        "startedAt": now,
        "completedAt": null,
        "updatedAt": now,
    });
    let mut created_run = world.event("run.created", thread_id, run);
    created_run["runId"] = json!(run_id);
    let mut updated_task = world.event("subagent.updated", thread_id, task);
    updated_task["nodeId"] = json!(task_id);
    world.write(vec![created_run, updated_task]).await;
    assert!(has_pending_wake().await);
}

/// A provider whose open stops for good once it has read its credential.
fn stuck_open() -> (Latch, LayerTest) {
    let started = Latch::default();
    let layer = LayerTest {
        idle_timeout_ms: Some(60_000),
        spawn_before_open: true,
        before_open: Some(before_open({
            let started = started.clone();
            move |_| {
                started.open();
                std::future::pending()
            }
        })),
        ..LayerTest::default()
    };
    (started, layer)
}

#[tokio::test]
async fn a_stopped_open_revokes_the_credential_issued_for_it() {
    let thread_id = "thread-1";
    let assert_gone = async |world: &World, config: &McpProviderSessionConfig| {
        assert_eq!(world.resolve(token(config)).await, None);
        assert!(world.mcp_sessions.read(thread_id).is_none());
        assert!(!world.is_reserved(config));
    };

    // While the provider starts.
    let (started, layer) = stuck_open();
    let world = layer.build();
    let session = world.create_thread(thread_id).await;
    let opening = tokio::spawn(world.opening(thread_id, &session));
    started.wait().await;
    let config = world.last_mcp_config();
    assert!(world.is_reserved(&config));
    assert!(world.resolve(token(&config)).await.is_some());
    world.interrupt(opening).await;
    assert_gone(&world, &config).await;

    // While the attachment of the published session is stored.
    let pause = Arc::new(Pause::default());
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        sink: Some(SinkHook::PauseAttach(Arc::clone(&pause))),
        ..LayerTest::default()
    }
    .build();
    let session = world.create_thread(thread_id).await;
    pause.arm();
    let opening = tokio::spawn(world.opening(thread_id, &session));
    pause.paused.wait().await;
    let config = world.last_mcp_config();
    assert!(world.resolve(token(&config)).await.is_some());
    world.interrupt(opening).await;
    assert_gone(&world, &config).await;
}

#[tokio::test]
async fn a_stopped_attach_revokes_the_credential_issued_for_it() {
    let pause = Arc::new(Pause::default());
    let layer = LayerTest {
        sink: Some(SinkHook::PauseAttach(Arc::clone(&pause))),
        ..LayerTest::default()
    };
    let shared = SharedSession::open(layer, "thread-owner", "thread-1", "native-1").await;
    let world = &shared.world;
    pause.arm();
    let resuming = tokio::spawn(shared.resume());
    pause.paused.wait().await;
    let config = world.mcp_sessions.read("thread-1").unwrap();
    assert!(world.is_reserved(&config));
    world.interrupt(resuming).await;
    assert_eq!(world.resolve(token(&config)).await, None);
    assert!(world.mcp_sessions.read("thread-1").is_none());
    assert!(!world.is_reserved(&config));
    let entry = world.manager.manager.sessions.get(&shared.session).unwrap();
    assert_eq!(entry.attached_thread_ids, ["thread-owner"]);
}

#[tokio::test]
async fn a_stopped_open_leaves_a_reused_credential_to_the_session_that_holds_it() {
    let (started, stop_next) = (Latch::default(), Arc::new(Mutex::new(false)));
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        before_open: Some(before_open({
            let (started, stop_next) = (started.clone(), Arc::clone(&stop_next));
            move |_| {
                let stops = *stop_next.lock().unwrap();
                let started = started.clone();
                async move {
                    if stops {
                        started.open();
                        std::future::pending::<()>().await;
                    }
                }
            }
        })),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-1";
    let first = world.create_thread(thread_id).await;
    world.open(thread_id, &first).await;
    let config = world.last_mcp_config();
    *stop_next.lock().unwrap() = true;
    let second = allocate::provider_session(INSTANCE, thread_id);
    let opening = tokio::spawn(world.opening(thread_id, &second));
    started.wait().await;
    world.interrupt(opening).await;
    assert!(world.resolve(token(&config)).await.is_some());
    assert!(!world.is_reserved(&config));
    world.close(&first).await.unwrap();
    assert_eq!(world.resolve(token(&config)).await, None);
}

#[tokio::test]
async fn a_release_keeps_a_credential_that_an_open_is_checking() {
    let pause = Arc::new(Pause::default());
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        pause_resolve: Some(Arc::clone(&pause)),
        ..LayerTest::default()
    }
    .build();
    let thread_id = "thread-1";
    let first = world.create_thread(thread_id).await;
    world.open(thread_id, &first).await;
    let config = world.last_mcp_config();
    let second = allocate::provider_session(INSTANCE, thread_id);
    pause.arm();
    let opening = tokio::spawn(world.opening(thread_id, &second));
    pause.paused.wait().await;
    world.close(&first).await.unwrap();
    assert!(world.resolve(token(&config)).await.is_some());

    // Once that open stops, the thread's next session takes the credential, and its end revokes
    // it.
    world.interrupt(opening).await;
    world.open(thread_id, &second).await;
    assert_eq!(
        world.last_mcp_config().provider_session_id,
        config.provider_session_id
    );
    world.close(&second).await.unwrap();
    assert_eq!(world.resolve(token(&config)).await, None);
}

/// Everything that is logged on this thread, as text.
#[derive(Clone, Default)]
struct Logged(Arc<Mutex<String>>);

impl tracing::field::Visit for Logged {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let line = format!("{field}={value:?}\n");
        self.0.lock().unwrap().push_str(&line);
    }
}

impl tracing::Subscriber for Logged {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        span.record(&mut self.clone());
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, values: &tracing::span::Record<'_>) {
        values.record(&mut self.clone());
    }

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        event.record(&mut self.clone());
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn no_log_line_or_error_tells_a_token() {
    let logged = Logged::default();
    // With one subscriber alive, a log call that another test's thread reaches first is off for
    // good.
    let _second = tracing::Dispatch::new(Logged::default());
    let _logging = tracing::subscriber::set_default(logged.clone());
    let settings = FakeServerSettings::new(&json!({
        "inferenceServers": {
            "rtx": { "baseUrl": "http://rtx.test/v1", "apiKey": "api-key-1", "enabled": true },
        },
        "providerInstances": { INSTANCE: { "driver": DRIVER, "inferenceServerId": "rtx" } },
        "projectSettingsOverrides": { "other": { "enableAgentBrowserAccess": true } },
    }));
    let world = LayerTest {
        sink: Some(SinkHook::FailRelease),
        capabilities: Some(exclusive_capabilities()),
        server_settings: Some(Arc::clone(&settings)),
        ..LayerTest::default()
    }
    .build()
    .with_services(|services| services.project_service = Some(Arc::new(FailingProjects)));
    let thread_id = "thread-1";
    let session = world.create_thread(thread_id).await;
    world.create_thread("thread-2").await;
    world.open(thread_id, &session).await;
    let config = world.last_mcp_config();
    let (_, issued) = world.prepare(thread_id).await;
    assert!(!issued);
    // A changed link replaces the credential.
    settings.update(&json!({ "providerInstances": {} }));
    let (replacement, issued) = world.prepare(thread_id).await;
    assert!(issued);
    let gateway = config.inference_gateway.as_ref().unwrap();
    let secrets = [
        token(&config),
        token(&replacement),
        &gateway.token,
        "api-key-1",
    ];

    let refused = world.opening("thread-2", &session).await.err().unwrap();
    let failed = world.close(&session).await.unwrap_err();
    let errors = format!("{refused:?} {refused} {failed:?} {failed}");
    let logged = logged.0.lock().unwrap().clone();
    // The failed lookup was logged, so this looks at what it means to.
    assert!(
        logged.contains("Could not resolve agent access; withholding browser and device tools.")
    );
    assert!(logged.contains("projects unreadable"));
    for secret in secrets {
        assert!(!logged.contains(secret), "the log tells {secret}");
        assert!(!errors.contains(secret), "an error tells {secret}");
    }
}

#[tokio::test]
async fn a_credential_serves_one_provider_instance() {
    let world = LayerTest::default().build();
    let thread_id = "thread-1";
    world.create_thread(thread_id).await;
    let (first, _) = world.prepare(thread_id).await;
    let manager = &world.manager.manager;
    let prepared = manager.prepare_mcp_session(thread_id, "codex-work").await;
    assert!(prepared.issued);
    let config = world.mcp_sessions.read(thread_id).unwrap();
    assert_eq!(config.provider_instance_id, "codex-work");
    assert_eq!(world.resolve(token(&first)).await, None);
}

/// A shared session whose second thread is loaded while linked environments are off.
async fn loaded_without_links(layer: LayerTest) -> (SharedSession, Arc<FakeServerSettings>) {
    let settings = FakeServerSettings::new(&json!({ "linkedEnvironmentsEnabled": false }));
    let layer = LayerTest {
        server_settings: Some(Arc::clone(&settings)),
        ..layer
    };
    let shared = SharedSession::open(layer, "thread-owner", "thread-1", "native-1").await;
    shared.resume().await.unwrap();
    (shared, settings)
}

const LINKS_ON: fn() -> Value = || json!({ "linkedEnvironmentsEnabled": true });

#[tokio::test]
async fn a_change_of_linked_environments_loads_an_idle_thread_again_once() {
    let (shared, settings) = loaded_without_links(LayerTest::default()).await;
    let state = || shared.world.provider.state();
    shared.resume().await.unwrap();
    assert_eq!(state().resume_count, 1);

    settings.update(&LINKS_ON());
    shared.resume().await.unwrap();
    shared.resume().await.unwrap();
    assert_eq!(state().resume_count, 2);
    assert_eq!(state().unloaded_native_thread_ids, ["native-1"]);
    assert_eq!((state().open_count, state().close_count), (1, 0));
}

#[tokio::test]
async fn a_change_of_linked_environments_waits_for_the_threads_work() {
    let working = Arc::new(Mutex::new(false));
    let (shared, settings) = loaded_without_links(LayerTest {
        has_pending_background_work_for_thread: Some(hook({
            let working = Arc::clone(&working);
            move || {
                let working = *working.lock().unwrap();
                async move { working }
            }
        })),
        ..LayerTest::default()
    })
    .await;
    let unloaded = || shared.world.provider.state().unloaded_native_thread_ids;
    settings.update(&LINKS_ON());

    *working.lock().unwrap() = true;
    shared.resume().await.unwrap();
    assert!(unloaded().is_empty());

    *working.lock().unwrap() = false;
    let turn = (shared.world).turn_input(shared.thread_id, &shared.provider_thread, 1);
    shared.runtime.start_turn(turn).await.unwrap();
    shared.resume().await.unwrap();
    assert!(unloaded().is_empty());
    assert_eq!(shared.world.provider.state().resume_count, 1);
}

#[tokio::test]
async fn a_thread_that_does_not_unload_in_time_is_still_loaded_again() {
    let unloading = Latch::default();
    let (shared, settings) = loaded_without_links(LayerTest {
        before_unload: Some(hook({
            let unloading = unloading.clone();
            move || {
                unloading.open();
                std::future::pending()
            }
        })),
        ..LayerTest::default()
    })
    .await;
    settings.update(&LINKS_ON());
    let resuming = tokio::spawn(shared.resume());
    unloading.wait().await;
    assert_eq!(shared.world.provider.state().resume_count, 1);
    shared.world.clock.adjust(UNLOAD_THREAD_TIMEOUT_MS).await;
    resuming.await.unwrap().unwrap();
    assert_eq!(shared.world.provider.state().resume_count, 2);
}

/// Opens an exclusive session again after linked environments changed; answers how often the
/// provider was opened.
async fn reopen_exclusive(
    layer: LayerTest,
    before_change: impl AsyncFnOnce(&World, &str, &Arc<dyn ProviderAdapterV2SessionRuntime>),
) -> usize {
    let settings = FakeServerSettings::new(&json!({}));
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        capabilities: Some(exclusive_capabilities()),
        server_settings: Some(Arc::clone(&settings)),
        ..layer
    }
    .build();
    let session = world.create_thread("thread-1").await;
    let runtime = world.open("thread-1", &session).await;
    before_change(&world, &session, &runtime).await;
    settings.update(&LINKS_ON());
    world.open("thread-1", &session).await;
    let state = world.provider.state();
    assert_eq!(state.close_count, state.open_count - 1);
    state.open_count
}

#[tokio::test]
async fn an_exclusive_session_reopens_only_when_nothing_would_be_lost() {
    let idle = async |_: &World, _: &str, _: &Arc<dyn ProviderAdapterV2SessionRuntime>| {};
    assert_eq!(reopen_exclusive(LayerTest::default(), idle).await, 2);

    let background_work = LayerTest {
        has_pending_background_work: Some(hook(|| async { true })),
        ..LayerTest::default()
    };
    assert_eq!(reopen_exclusive(background_work, idle).await, 1);

    let turn =
        async |world: &World, session: &str, runtime: &Arc<dyn ProviderAdapterV2SessionRuntime>| {
            let provider_thread = world.provider_thread("thread-1", session, "native-1");
            let turn = world.turn_input("thread-1", &provider_thread, 1);
            runtime.start_turn(turn).await.unwrap();
        };
    assert_eq!(reopen_exclusive(LayerTest::default(), turn).await, 1);

    let request =
        async |world: &World, session: &str, _: &Arc<dyn ProviderAdapterV2SessionRuntime>| {
            let provider_thread = world.provider_thread("thread-1", session, "native-1");
            let request = pending_runtime_request(world, "thread-1", session, &provider_thread);
            world.write(request.events).await;
        };
    assert_eq!(reopen_exclusive(LayerTest::default(), request).await, 1);

    let background_task =
        async |world: &World, session: &str, _: &Arc<dyn ProviderAdapterV2SessionRuntime>| {
            let mut provider_thread = world.provider_thread("thread-1", session, "native-1");
            provider_thread["pendingBackgroundTasks"] =
                json!([{ "taskId": "task-1", "description": "build", "startedAt": world.now() }]);
            let mut updated = world.event("provider-thread.updated", "thread-1", provider_thread);
            updated["driver"] = json!(DRIVER);
            world.write(vec![updated]).await;
        };
    assert_eq!(
        reopen_exclusive(LayerTest::default(), background_task).await,
        1
    );
}

/// `(reached, go_on)` of the next reading of the settings.
type Gate = Arc<Mutex<Option<(Latch, Latch)>>>;

struct GatedSettings(Gate);

impl RunExecutionServerSettings for GatedSettings {
    fn get_settings(&self) -> BoxFuture<'_, Result<ServerSettings, BoxError>> {
        let gate = self.0.lock().unwrap().take();
        Box::pin(async move {
            if let Some((reached, go_on)) = gate {
                reached.open();
                go_on.wait().await;
            }
            Ok(ServerSettings::default())
        })
    }
}

fn world_with_gated_settings() -> (World, Gate) {
    let gate = Gate::default();
    let world = LayerTest::default().build().with_services(|services| {
        services.server_settings = Some(Arc::new(GatedSettings(Arc::clone(&gate))));
    });
    (world, gate)
}

/// Closes the shared session of "thread-owner" while "thread-1" attaches to it.
async fn release_during_an_attach(world: &World, gate: &Gate) {
    let session = world.create_thread("thread-owner").await;
    let runtime = world.open("thread-owner", &session).await;
    let provider_thread = world.provider_thread("thread-1", &session, "native-1");
    let (reached, go_on) = (Latch::default(), Latch::default());
    *gate.lock().unwrap() = Some((reached.clone(), go_on.clone()));
    let resuming = tokio::spawn(runtime.resume_thread(resume_input(provider_thread)));
    reached.wait().await;
    world.close(&session).await.unwrap();
    go_on.open();
    assert!(resuming.await.unwrap().is_err());
    world.manager.manager.owned.settled().await;
}

#[tokio::test]
async fn a_session_released_while_a_thread_attaches_leaves_no_credential() {
    let (world, gate) = world_with_gated_settings();
    world.create_thread("thread-1").await;
    release_during_an_attach(&world, &gate).await;
    assert!(world.mcp_sessions.read("thread-1").is_none());
}

#[tokio::test]
async fn a_session_released_while_a_thread_attaches_leaves_the_credential_of_another_one() {
    let (world, gate) = world_with_gated_settings();
    let own = world.create_thread("thread-1").await;
    world.open("thread-1", &own).await;
    let config = world.last_mcp_config();
    release_during_an_attach(&world, &gate).await;
    assert!(!world.is_reserved(&config));
    assert!(world.resolve(token(&config)).await.is_some());
}

/// Two opens of "thread-1" in their handshakes; the second one reused the first one's credential.
struct TwoOpens {
    world: World,
    openings: [tokio::task::JoinHandle<
        ProviderSessionManagerV2Result<Arc<dyn ProviderAdapterV2SessionRuntime>>,
    >; 2],
    finish: [Latch; 2],
    config: McpProviderSessionConfig,
}

async fn two_opens() -> TwoOpens {
    let gates: Arc<Mutex<Vec<(Latch, Latch)>>> = Arc::default();
    let world = LayerTest {
        idle_timeout_ms: Some(60_000),
        // The provider reads its credential before the handshake.
        spawn_before_open: true,
        before_open: Some(before_open({
            let gates = Arc::clone(&gates);
            move |_| {
                let (reached, go_on) = (Latch::default(), Latch::default());
                gates.lock().unwrap().push((reached.clone(), go_on.clone()));
                async move {
                    reached.open();
                    go_on.wait().await;
                }
            }
        })),
        ..LayerTest::default()
    }
    .build();
    let first = world.create_thread("thread-1").await;
    let second = allocate::provider_session(INSTANCE, "thread-1");
    let first = tokio::spawn(world.opening("thread-1", &first));
    settle().await;
    let second = tokio::spawn(world.opening("thread-1", &second));
    settle().await;
    let finish = std::array::from_fn(|index| {
        let (reached, go_on) = gates.lock().unwrap()[index].clone();
        assert!(reached.is_open());
        go_on
    });
    let configs = world.provider.mcp_configs();
    let config = configs[0].clone().unwrap();
    assert_eq!(token(configs[1].as_ref().unwrap()), token(&config));
    TwoOpens {
        world,
        openings: [first, second],
        finish,
        config,
    }
}

#[tokio::test]
async fn a_stopped_open_keeps_a_credential_that_another_open_reserved() {
    let TwoOpens {
        world,
        openings: [first, second],
        finish,
        config,
    } = two_opens().await;
    first.abort();
    settle().await;
    assert!(world.is_reserved(&config));
    finish[1].open();
    second.await.unwrap().unwrap();
    assert!(world.resolve(token(&config)).await.is_some());
}

#[tokio::test]
async fn a_stopped_open_keeps_a_credential_that_a_live_session_took() {
    let TwoOpens {
        world,
        openings: [first, second],
        finish,
        config,
    } = two_opens().await;
    finish[1].open();
    second.await.unwrap().unwrap();
    world.interrupt(first).await;
    assert!(!world.is_reserved(&config));
    assert!(world.resolve(token(&config)).await.is_some());
}

#[tokio::test]
async fn the_last_stopped_open_revokes_the_credential_that_both_had() {
    let TwoOpens {
        world,
        openings: [first, second],
        config,
        ..
    } = two_opens().await;
    first.abort();
    settle().await;
    assert!(world.resolve(token(&config)).await.is_some());
    world.interrupt(second).await;
    assert_eq!(world.resolve(token(&config)).await, None);
    assert!(world.mcp_sessions.read("thread-1").is_none());
}
