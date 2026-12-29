//! The answers with an agent behind them: `agent.cjs` of the management recording, or a smaller one.

use std::path::Path;

use futures::StreamExt as _;
use ortres_protocol::{Router, Session};
use ortres_provider::provider_acp::server_adapter::acp_mcp_call_launcher::{
    AcpProviderThreadInput, make_provider_thread,
};
use ortres_provider::provider_acp_registry::server_acp_registry_runtime_coordinator::make;
use ortres_provider::provider_acp_registry::server_acp_registry_support::paths::AcpRegistryInspection;
use ortres_provider::provider_acp_registry::server_acp_registry_support::with_cline_thinking::{
    AcpSpawnInput, ResolvedAcpRegistryAgent,
};
use ortres_provider::provider_acp_registry::server_auth::{
    AcpAuthRuntimeFactory, AcpRegistryAuthCatalog, AcpRegistryAuthOptions, AcpRegistryAuthServices,
    make_acp_registry_auth,
};
use ortres_provider::provider_acp_registry::server_probe::acp_registry_probe_result::{
    AcpRegistryCatalog, AcpSessionRuntimeOptions,
};
use ortres_provider::provider_core::server_driver::ProviderDriverCreateInput;
use ortres_provider::provider_core::server_provider_adapter::{
    ProviderAdapterV2ReadThreadSnapshotInput, ProviderAdapterV2ResumeThreadInput,
};
use ortres_provider::provider_core::server_provider_auth_flow::{
    ProviderAuthScope, ProviderAuthStartOptions,
};
use ortres_provider::provider_core::server_provider_continuation_requests;
use ortres_provider::server_mcp_provider_sessions;
use ortres_shared::pty_adapter::{
    PtyAdapter, PtyExitEvent, PtyProcess, PtySpawnError, PtySpawnInput,
};
use ortres_store::migrations::LATEST_MIGRATION_ID;
use pretty_assertions::{assert_eq, assert_ne};

use super::*;
use crate::acp_registry_host::tests::test_process_host;
use crate::acp_registry_management::routes_with;
use crate::acp_registry_management::tests::{FIXTURE, SCOPES, golden, node_program, request};
use crate::db::Store;
use crate::node_calls::NodeCalls;
use crate::orchestrator_runtime::node_agents::{ThreadAgents, ThreadAgentsInput};
use crate::provider::built_in_drivers::tests::{acp_agent_on, registry};
use crate::provider::drivers::antigravity_driver::driver_tests::{Fixture, soon};
use crate::provider::provider_instance_registry::Scope;
use crate::without_node::acp_registry_catalog::tests::{Home, until_gone};
use crate::without_node::acp_registry_catalog::{AgentPty, AgentRuntimes};
use crate::without_node::new_database;
use crate::without_node::provider_answers::tests::told_registry;
use crate::without_node::session_instances::tests::providers;

/// The agent of the recording, which also answers a turn.
pub(crate) fn write_recorded_agent(folder: &Path) -> String {
    let resumed = r#""session/resume": () => ({}),"#;
    let prompted = r#""session/prompt": ({ sessionId }) => {
    const update = { sessionUpdate: "agent_message_chunk", content: { type: "text", text: "Going on" } };
    const params = { sessionId, update };
    process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", method: "session/update", params })}\n`);
    return { stopReason: "end_turn" };
  },"#;
    let agent = golden(&format!("{FIXTURE}/agent.cjs"));
    assert_eq!(agent.matches(resumed).count(), 1);
    let script = folder.join("agent.cjs");
    std::fs::write(
        &script,
        agent.replace(resumed, &format!("{resumed}\n{prompted}")),
    )
    .unwrap();
    text(&script)
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().to_owned()
}

/// The requests that the agent of `state` got: the method and the session.
fn asked_of(state: &Path) -> Vec<(String, Value)> {
    let log = std::fs::read_to_string(state.join("requests.ndjson")).unwrap_or_default();
    let requests = log
        .lines()
        .map(|line| -> Value { serde_json::from_str(line).unwrap() });
    requests
        .map(|request| {
            let method = request["method"].as_str().unwrap().to_owned();
            (method, request["params"]["sessionId"].clone())
        })
        .collect()
}

/// A server without Node whose instance `lab` runs the recorded agent.
struct Lab {
    node: Arc<NodeCalls>,
    db: Arc<Store>,
    /// What the provider registry was asked.
    told: Arc<Mutex<Vec<Value>>>,
    _home: Home,
    _fixture: Fixture,
    _scope: Scope,
}

impl Lab {
    async fn new(program: &str, profile: &str) -> Self {
        let home = Home::new();
        let folder = |name: &str| {
            let folder = home.path.join(name);
            std::fs::create_dir_all(&folder).unwrap();
            folder
        };
        let (work, state, state_dir) = (folder("work"), folder("agent"), folder("userdata"));
        let database = state_dir.join("statev2.sqlite");
        new_database::ensure(&database, &mut |_| {}).unwrap();
        let rows = golden(&format!("{FIXTURE}/imported.sql"));
        let project = rows.lines().next().unwrap();
        assert!(project.contains("INTO projection_projects "));
        let project = project.replace("<workspace>", &text(&work));
        let connection = rusqlite::Connection::open(&database).unwrap();
        connection.execute_batch(&project).unwrap();
        drop(connection);

        let catalog = Arc::new(home.offline_catalog());
        let fixture = Fixture::new();
        let runtimes = AgentRuntimes {
            catalog: Arc::clone(&catalog),
            host: test_process_host(),
        };
        let driver = acp_agent_on(&fixture, Arc::clone(&catalog) as _, Arc::new(runtimes));
        let environment: Vec<Value> = ["PATH", "SystemRoot", "TEMP", "TMP", "HOME", "USERPROFILE"]
            .into_iter()
            .filter_map(|name| Some((name, std::env::var(name).ok()?)))
            .map(|(name, value)| json!({ "name": name, "value": value, "sensitive": false }))
            .collect();
        let entry = json!({
            "driver": "acpRegistry",
            "enabled": true,
            "environment": environment,
            "config": {
                "source": "local",
                "commandPath": program,
                "commandArgs": [write_recorded_agent(&home.path), profile, state],
            },
        });
        let (services, scope) = registry(driver, entry).await;
        let instance = services.registry.get_instance("lab").unwrap();
        soon((instance.snapshot.refresh)()).await;
        let (registry, told) = told_registry();
        let providers = Providers {
            registry,
            ..providers(services.registry)
        };
        let (_, registered) = watch::channel(Some(Arc::new(providers)));
        let settings = SettingsService::open(&state_dir, database.clone()).unwrap();
        let node = Arc::new(NodeCalls::default());
        node.answer_here(answer_here(catalog, make(), registered, settings));
        Self {
            node,
            db: Arc::new(Store::new(database, LATEST_MIGRATION_ID)),
            told,
            _home: home,
            _fixture: fixture,
            _scope: scope,
        }
    }

    /// The exit of a client's request about `lab`.
    async fn exit(&self, tag: &str, extra: Value) -> Value {
        let mut payload = json!({ "instanceId": "lab", "projectId": "<project>" });
        let fields = extra.as_object().unwrap().clone();
        payload.as_object_mut().unwrap().extend(fields);
        let scopes = SCOPES.iter().map(|&scope| scope.to_owned()).collect();
        let router = routes_with(
            Router::new(),
            &Arc::new(scopes),
            &self.db,
            &self.node,
            test_process_host,
        );
        let mut session = Session::new(Arc::new(router), Vec::new());
        session.handle_value(&request(tag, &payload));
        soon(session.next()).await.encode()["exit"].take()
    }

    async fn value(&self, tag: &str, extra: Value) -> Value {
        let mut exit = self.exit(tag, extra).await;
        assert_eq!(exit["_tag"], "Success", "{tag}: {exit}");
        exit["value"].take()
    }

    fn told(&self) -> Vec<Value> {
        std::mem::take(&mut *lock(&self.told))
    }
}

#[tokio::test]
async fn manages_the_sessions_and_model_providers_of_an_agent() {
    let Some(program) = node_program() else {
        eprintln!("SKIPPED: this needs node");
        return;
    };
    let lab = Lab::new(&program, "full").await;
    let ids = |listed: &Value| -> Vec<String> {
        let sessions = listed["sessions"].as_array().unwrap();
        let ids = sessions.iter().map(|session| session["sessionId"].as_str());
        ids.map(|id| id.unwrap().to_owned()).collect()
    };
    let listed = lab.value("server.listAcpRegistrySessions", json!({}));
    assert!(ids(&listed.await).contains(&"s2".to_owned()));
    let deleting = lab.value(
        "server.deleteAcpRegistrySession",
        json!({ "sessionId": "s2" }),
    );
    assert_eq!(deleting.await, json!({ "deleted": true }));
    let listed = lab.value("server.listAcpRegistrySessions", json!({}));
    let left = ids(&listed.await);
    assert!(left.contains(&"s1".to_owned()) && !left.contains(&"s2".to_owned()));
    assert_eq!(lab.told(), Vec::<Value>::new());

    // Closes the sessions of the agent, sets, and probes again.
    let main = json!({ "providerId": "main" });
    let mut route = main.clone();
    route["apiType"] = json!("openai");
    route["baseUrl"] = json!("https://models.example/v1");
    let set = lab.value("server.setAcpRegistryProvider", route);
    assert_eq!(set.await, json!({ "configured": true }));
    let refreshed = json!(["refreshInstance", "lab"]);
    assert_eq!(lab.told(), std::slice::from_ref(&refreshed));
    let current = async || {
        let listed = lab.value("server.listAcpRegistryProviders", json!({}));
        listed.await["providers"][0]["current"]["apiType"].clone()
    };
    assert_eq!(current().await, "openai");
    let disabled = lab.value("server.disableAcpRegistryProvider", main);
    assert_eq!(disabled.await, json!({ "disabled": true }));
    assert_eq!(lab.told(), std::slice::from_ref(&refreshed));
    assert_eq!(current().await, Value::Null);

    let about = json!({ "instanceId": "lab" });
    let refreshing = lab.node.call("acpManagementRefresh", about, OPERATION_TTL);
    assert_eq!(refreshing.await, Ok(Value::Null));
    assert_eq!(lab.told(), [refreshed]);
}

/// Where Node is, it words this one.
#[tokio::test]
async fn says_why_an_agent_broke_off() {
    let Some(program) = node_program() else {
        eprintln!("SKIPPED: this needs node");
        return;
    };
    let lab = Lab::new(&program, "exits").await;
    let recorded = golden(&format!("{FIXTURE}/node.ndjson"));
    let mut cases = recorded
        .lines()
        .map(|line| -> Value { serde_json::from_str(line).unwrap() });
    let recorded = cases.find(|case| case["name"] == "exits.list").unwrap();
    let exit = lab.exit("server.listAcpRegistrySessions", json!({})).await;
    assert_eq!(exit, recorded["exit"]);
}

/// First what the import does with a native session, then what the thread does with it.
#[tokio::test]
async fn goes_on_with_an_imported_session_in_a_thread() {
    let Some(program) = node_program() else {
        eprintln!("SKIPPED: this needs node");
        return;
    };
    let home = Home::new();
    let state = home.path.join("agent");
    std::fs::create_dir(&state).unwrap();
    let catalog = Arc::new(home.offline_catalog());
    let state_dir = home.path.join("userdata");
    std::fs::create_dir_all(&state_dir).unwrap();
    let database = state_dir.join("statev2.sqlite");
    new_database::ensure(&database, &mut |_| {}).unwrap();
    let settings = SettingsService::open(&state_dir, database).unwrap();
    // An agent of a thread is resolved from what the thread knows, without the providers.
    let (_, registered) = watch::channel(None);
    let node = Arc::new(NodeCalls::default());
    node.answer_here(answer_here(
        Arc::clone(&catalog),
        make(),
        registered,
        settings,
    ));
    let path = |name: &str| text(&home.path.join(name));
    let host = json!({
        "paths": {
            "cwd": path(""),
            "baseDir": path(""),
            "stateDir": path("userdata"),
            "providerStatusCacheDir": path("cache"),
            "attachmentsDir": path("attachments"),
        },
        "selfInvocation": { "command": "/opt/ortres" },
        "legacySubagentThreadIds": [],
        "nativeEvents": false,
    });
    let agents = ThreadAgents::new(ThreadAgentsInput {
        node,
        host: serde_json::from_value(host).unwrap(),
        mcp_sessions: server_mcp_provider_sessions::make(),
        continuation_requests: server_provider_continuation_requests::layer(),
        process: test_process_host(),
        session_runtimes: Some(Arc::new(move |host| {
            let catalog = Arc::clone(&catalog);
            AgentRuntimes { catalog, host }.session_runtimes()
        })),
    });
    let adapter = (agents.make_adapter())(ProviderDriverCreateInput {
        instance_id: "lab".to_owned(),
        display_name: None,
        accent_color: None,
        environment: Vec::new(),
        enabled: true,
        config: json!({
            "source": "local",
            "commandPath": program,
            "commandArgs": [write_recorded_agent(&home.path), "storied", state],
        }),
        inference_server_id: None,
    });
    let adapter = adapter.await.unwrap_or_else(|error| panic!("{error}"));
    let selection = json!({ "instanceId": "lab", "model": "default" });
    let policy = json!({
        "runtimeMode": "approval-required",
        "interactionMode": "default",
        "cwd": home.path,
    });
    let open = |session: &str| {
        let input = json!({
            "threadId": "thread",
            "providerSessionId": session,
            "modelSelection": selection,
            "runtimePolicy": policy,
            "initialNativeThreadId": "s1",
        });
        adapter.open_session(serde_json::from_value(input).unwrap())
    };
    let imported = make_provider_thread(
        AcpProviderThreadInput {
            driver: "acpRegistry",
            provider_instance_id: "lab",
            app_thread_id: json!("thread"),
            provider_session_id: Value::Null,
            native_thread_id: "s1",
            owner_node_id: None,
            forked_from: None,
            item_identity_version: Some(2),
            now: "2026-01-01T00:00:00.000Z",
        },
        |_, _, native| format!("provider-thread:{native}"),
    );

    let session = soon(open("import")).await;
    let session = session.unwrap_or_else(|error| panic!("{error}"));
    let reading = session.read_thread_snapshot(ProviderAdapterV2ReadThreadSnapshotInput {
        provider_thread: imported.clone(),
    });
    let snapshot = soon(reading).await.unwrap();
    let history = json!(snapshot.messages).to_string();
    for told in ["Fix the build", "Fixed it"] {
        assert!(history.contains(told), "{history}");
    }
    if let Some(closing) = session.close() {
        soon(closing).await;
    }

    let session = soon(open("thread")).await;
    let session = session.unwrap_or_else(|error| panic!("{error}"));
    let mut events = session.events();
    let resuming = session.resume_thread(ProviderAdapterV2ResumeThreadInput {
        provider_thread: imported,
        thread_id: Some("thread".to_owned()),
        model_selection: None,
        runtime_policy: None,
        imported_native_session: Some(true),
    });
    let thread = soon(resuming).await.unwrap();
    assert_eq!(thread["nativeThreadRef"]["nativeId"], "s1");
    let turn = json!({
        "appThread": { "id": "thread", "title": "First session" },
        "threadId": "thread",
        "runId": "run",
        "runOrdinal": 1,
        "providerTurnOrdinal": 1,
        "attemptId": "attempt",
        "rootNodeId": "root-node",
        "providerThread": thread,
        "message": {
            "messageId": "message",
            "text": "Go on",
            "attachments": [],
            "createdBy": "user",
            "creationSource": "web",
        },
        "modelSelection": selection,
        "runtimePolicy": policy,
    });
    let turn = session.start_turn(serde_json::from_value(turn).unwrap());
    soon(turn).await.unwrap();
    let end = soon(async {
        loop {
            let event = events.next().await.expect("the session goes on").unwrap();
            let event = serde_json::to_value(event).unwrap();
            if event["type"] == "turn.terminal" {
                return event;
            }
        }
    });
    assert_eq!(end.await["status"], "completed");
    if let Some(closing) = session.close() {
        soon(closing).await;
    }
    let asked = asked_of(&state);
    let prompt = ("session/prompt".to_owned(), json!("s1"));
    assert_eq!(asked.iter().filter(|asked| **asked == prompt).count(), 1);
    assert!(asked.iter().all(|(method, _)| method != "session/new"));
}

/// Writes down the temporary folder of each start, and signs in in a terminal.
const UNPACKING: &str = r#"
const temp = process.env[process.platform === "win32" ? "TEMP" : "TMPDIR"];
require("node:fs").appendFileSync(process.argv[2], `${temp}\n`);
const answers = {
  initialize: {
    protocolVersion: 1,
    agentCapabilities: {},
    authMethods: [{ id: "terminal", name: "Terminal", type: "terminal", args: ["login"] }],
  },
  "session/new": { sessionId: "verified" },
};
require("node:readline")
  .createInterface({ input: process.stdin })
  .on("line", (line) => {
    const { id, method } = JSON.parse(line);
    if (id === undefined || method === undefined) return;
    const result = answers[method] ?? {};
    process.stdout.write(`${JSON.stringify({ jsonrpc: "2.0", id, result })}\n`);
  })
  .on("close", () => process.exit(0));
"#;

/// Finds one agent, as [`Catalog`] would find one that unpacks itself.
struct OneAgent(AcpSpawnInput);

impl AcpRegistryCatalog for OneAgent {
    fn resolve<'a>(
        &'a self,
        _: &'a AcpRegistrySettings,
        _: &'a str,
        _: &'a HashMap<String, String>,
    ) -> BoxFuture<'a, Result<ResolvedAcpRegistryAgent, AcpRegistryError>> {
        let agent = ResolvedAcpRegistryAgent {
            agent: None,
            distribution: "binary".to_owned(),
            spawn: self.0.clone(),
        };
        std::future::ready(Ok(agent)).boxed()
    }
}

impl AcpRegistryAuthCatalog for OneAgent {
    fn inspect<'a>(
        &'a self,
        _: &'a AcpRegistrySettings,
        _: &'a HashMap<String, String>,
    ) -> BoxFuture<'a, Result<AcpRegistryInspection, AcpRegistryError>> {
        let ready = AcpRegistryInspection::Ready {
            agent_id: "antigravity-acp".to_owned(),
            version: Some("1.0.0".to_owned()),
            distribution: "binary".to_owned(),
            documentation_url: None,
        };
        std::future::ready(Ok(ready)).boxed()
    }
}

type OnExit = Box<dyn Fn(PtyExitEvent) + Send + Sync>;

/// A terminal whose program ends when the test says so.
#[derive(Clone, Default)]
struct Terminal {
    environment: Arc<Mutex<Option<HashMap<String, String>>>>,
    exit: Arc<Mutex<Option<OnExit>>>,
}

impl PtyAdapter for Terminal {
    fn spawn(&self, input: &PtySpawnInput) -> Result<Box<dyn PtyProcess>, PtySpawnError> {
        *lock(&self.environment) = Some(input.env.clone());
        Ok(Box::new(self.clone()))
    }
}

impl PtyProcess for Terminal {
    fn pid(&self) -> i64 {
        1
    }
    fn write(&self, _: &[u8]) {}
    fn resize(&self, _: u16, _: u16) {}
    fn kill(&self, _: Option<&str>) {}
    fn on_data(&self, _: Box<dyn Fn(Vec<u8>) + Send + Sync>) -> Box<dyn Fn() + Send + Sync> {
        Box::new(|| {})
    }
    fn on_exit(&self, callback: OnExit) -> Box<dyn Fn() + Send + Sync> {
        *lock(&self.exit) = Some(callback);
        Box::new(|| {})
    }
}

#[tokio::test]
async fn removes_the_folder_of_each_start_during_a_sign_in_in_a_terminal() {
    let Some(program) = node_program() else {
        eprintln!("SKIPPED: this needs node");
        return;
    };
    let home = Home::new();
    let catalog = Arc::new(home.offline_catalog());
    let (script, folders) = (home.path.join("agent.cjs"), home.path.join("folders"));
    std::fs::write(&script, UNPACKING).unwrap();
    let unpacking = catalog.unpacking_environment(std::env::vars().collect());
    let agent = OneAgent(AcpSpawnInput {
        command: program,
        args: vec![text(&script), text(&folders)],
        cwd: text(&home.path),
        env: Some(unpacking),
        extend_env: None,
        shell: Some(false),
    });
    let terminal = Terminal::default();
    let scope = ProviderAuthScope::make();
    let settings = json!({ "enabled": true, "agentId": "antigravity-acp" });
    let controller = make_acp_registry_auth(
        AcpRegistryAuthOptions {
            instance_id: "lab".to_owned(),
            settings: serde_json::from_value(settings).unwrap(),
            cwd: text(&home.path),
            environment: HashMap::new(),
            on_changed: Arc::new(|_| std::future::ready(()).boxed()),
        },
        AcpRegistryAuthServices {
            catalog: Arc::new(agent),
            runtimes: Arc::new(AgentRuntimes {
                catalog: Arc::clone(&catalog),
                host: test_process_host(),
            }),
            pty: Some(Arc::new(AgentPty {
                catalog,
                pty: Arc::new(terminal.clone()),
            })),
            coordinator: None,
        },
        &scope,
    );
    let mut states = std::pin::pin!(controller.subscribe("owner"));
    soon(async {
        while let Some(state) = states.next().await {
            if state.methods.is_some_and(|methods| !methods.is_empty()) {
                break;
            }
        }
    })
    .await;
    let options = ProviderAuthStartOptions {
        method_id: Some("terminal".to_owned()),
        ..ProviderAuthStartOptions::default()
    };
    controller.start("owner", options).await.unwrap();
    soon(async {
        while lock(&terminal.exit).is_none() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    let environment = lock(&terminal.environment).take().unwrap();
    let in_terminal = &environment[if cfg!(windows) { "TEMP" } else { "TMPDIR" }];
    assert!(std::fs::exists(in_terminal).unwrap());
    let ended = PtyExitEvent {
        exit_code: 0,
        signal: None,
    };
    lock(&terminal.exit).as_ref().unwrap()(ended);
    until_gone(in_terminal).await;
    soon(async {
        while let Some(state) = states.next().await {
            assert_ne!(state.phase, "failed", "{state:?}");
            if state.phase == "succeeded" {
                break;
            }
        }
    })
    .await;
    soon(scope.close()).await;

    // One to find the methods, one to sign in, and one to see that it worked.
    let folders = std::fs::read_to_string(folders).unwrap();
    let mut folders: Vec<&str> = folders.lines().collect();
    assert_eq!(folders.len(), 3);
    for folder in &folders {
        assert_ne!(folder, in_terminal);
        until_gone(folder).await;
    }
    folders.sort_unstable();
    folders.dedup();
    assert_eq!(folders.len(), 3);
}

#[tokio::test]
async fn leaves_no_folder_of_an_agent_that_cannot_start() {
    let home = Home::new();
    let catalog = Arc::new(home.offline_catalog());
    let environment = catalog.unpacking_environment(HashMap::new());
    let root = environment[if cfg!(windows) { "TEMP" } else { "TMPDIR" }].clone();
    let runtimes = AgentRuntimes {
        catalog,
        host: test_process_host(),
    };
    let options = AcpSessionRuntimeOptions {
        spawn: AcpSpawnInput {
            command: text(&home.path.join("missing-agent")),
            args: Vec::new(),
            cwd: text(&home.path),
            env: Some(environment),
            extend_env: None,
            shell: Some(false),
        },
        cwd: text(&home.path),
        client_capabilities: json!({}),
        client_name: "test",
        client_version: "0.0.0",
        authenticate_on_auth_required: false,
        auth_method_id: None,
        on_initialized: None,
    };
    let started = soon(AcpAuthRuntimeFactory::build(&runtimes, options)).await;
    assert!(started.is_err());
    // The start made it, so an empty one means that its own folder was there and went.
    let left = || std::fs::read_dir(&root).unwrap().count();
    soon(async {
        while left() > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
}
