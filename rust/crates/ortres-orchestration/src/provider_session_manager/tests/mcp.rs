//! MCP credentials, and what agents may use through them.

use std::collections::HashSet;

use ortres_provider::provider_core::server_id_allocator::allocate;
use ortres_provider::server_mcp_session::McpProviderSessionConfig;

use super::super::test_fixture::*;
use super::*;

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
