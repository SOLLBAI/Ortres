//! The cases of `driver.test.ts` over a fake Pi: a Node script that answers RPC by its folder.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use ortres_shared::agent_scope::{AgentScopeCommand, AgentScopeShape};

use super::*;
use crate::provider_acp::server_adapter::acp_wire_test_support::{
    WireSession, last_item, last_turn, selection,
};
use crate::provider_core::server_driver_snapshot_test_support::{
    recording_spawner, snapshot_services,
};
use crate::provider_core::server_snapshot::ManagedServerProvider;
use crate::provider_omp::server::{default_omp_config, omp_driver};
use crate::provider_pi::server_adapter::fake_pi::{FAKE_SESSION_FILE, FakePi, resolve_spawn};
use crate::provider_pi::server_adapter::{
    PI_INHERIT_MODEL_SLUG, PiAdapterServices, PiProviderHost, PiTimeouts,
};
use crate::server_rpc::ResolvedSpawnCommand;

const INSTANCE: &str = "pi-workspace-test";

/// `argv`: the launch log, the discovery answers, then Pi's own arguments.
const FAKE_PI: &str = r#"
const fs = require("fs");
const path = require("path");
const [log, answers, ...args] = process.argv.slice(1);
const cwd = process.cwd();
fs.appendFileSync(log, JSON.stringify({ args, cwd, agentDir: process.env.PI_CODING_AGENT_DIR }) + "\n");
const discovery = JSON.parse(fs.readFileSync(answers, "utf8"));
const folder = path.basename(cwd);
const commands = [{ name: "skill:personal", source: "skill",
  sourceInfo: { scope: "user", path: "/home/.pi/agent/skills/personal/SKILL.md" } }];
if (folder !== "pi-status-probe") {
  commands.push({ name: "skill:" + folder, source: "skill",
    sourceInfo: { scope: "project", path: cwd + "/.agents/skills/SKILL.md" } });
  commands.push({ name: "prompt-" + folder, source: "prompt" });
}
require("readline").createInterface({ input: process.stdin }).on("line", (line) => {
  const request = JSON.parse(line);
  const failed = folder === "failed" && request.type === "get_commands";
  const data = request.type === "get_commands" ? { commands }
    : request.type === "get_available_models" ? { models: discovery.models }
    : request.type === "get_state" ? discovery.state : {};
  process.stdout.write(JSON.stringify({ type: "response", id: request.id, success: !failed, data,
    error: failed ? "commands unavailable" : undefined }) + "\n");
});
"#;

struct NoScope;

impl AgentScopeShape for NoScope {
    fn wrap(
        &self,
        command: String,
        args: Vec<String>,
        _name: String,
        _thread_id: Option<String>,
        _env: Option<HashMap<String, String>>,
        _survives_restart: Option<bool>,
        _shared: Option<bool>,
    ) -> Pin<Box<dyn Future<Output = AgentScopeCommand> + Send>> {
        Box::pin(async move {
            AgentScopeCommand {
                command,
                args,
                unit: None,
            }
        })
    }

    fn oom_killed(&self, _thread_id: String) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        Box::pin(async { false })
    }

    fn stop(&self, _unit: String) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async {})
    }

    fn kill(&self, _thread_id: String) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        Box::pin(async { false })
    }

    fn clear(&self, _thread_id: String) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async {})
    }
}

struct Machine {
    folder: tempfile::TempDir,
    env: PiDriverEnv,
    /// The commands `resolve_spawn` was asked for.
    resolved: Arc<Mutex<Vec<String>>>,
}

impl Machine {
    fn path(&self, name: &str) -> String {
        let path: PathBuf = self.folder.path().join(name);
        std::fs::create_dir_all(&path).expect("folder");
        path.to_string_lossy().into_owned()
    }

    fn launches(&self) -> Vec<Value> {
        std::fs::read_to_string(self.folder.path().join("launches.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("launch"))
            .collect()
    }
}

fn machine(models: Value, state: Value) -> Machine {
    let folder = tempfile::tempdir().expect("folder");
    let root = folder.path().to_string_lossy().into_owned();
    let log = folder.path().join("launches.jsonl");
    let log = log.to_string_lossy().into_owned();
    let answers = folder.path().join("answers.json");
    std::fs::write(
        &answers,
        json!({ "models": models, "state": state }).to_string(),
    )
    .expect("answers");
    let answers = answers.to_string_lossy().into_owned();
    let resolved: Arc<Mutex<Vec<String>>> = Arc::default();
    let recorded = Arc::clone(&resolved);
    let (spawn_and_collect, _) = recording_spawner(|_| ("pi 1.0.2\n".to_owned(), 0));
    let adapter = PiAdapterV2DriverEnv {
        adapter: PiAdapterServices {
            resolve_spawn: Arc::new(move |command, args, _env| {
                recorded
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(command);
                let mut relayed = vec![
                    "-e".to_owned(),
                    FAKE_PI.to_owned(),
                    log.clone(),
                    answers.clone(),
                ];
                relayed.extend(args);
                Ok(ResolvedSpawnCommand {
                    command: "node".to_owned(),
                    args: relayed,
                    shell: false,
                })
            }),
            agent_scope: Arc::new(NoScope),
            host: PiProviderHost {
                cwd: root.clone(),
                provider_status_cache_dir: root.clone(),
                resolve_attachment_path: Arc::new(|_| None),
                resolve_extracted_text_path: None,
                track_agent: None,
            },
            mcp_sessions: crate::server_mcp_provider_sessions::layer(),
            log_warning: Arc::new(|_, _| {}),
            timeouts: PiTimeouts::default(),
        },
        continuation_requests: crate::provider_core::server_provider_continuation_requests::layer(),
        gateway_access: None,
        host_environment: ["PATH", "SystemRoot"]
            .into_iter()
            .filter_map(|name| Some((name.to_owned(), std::env::var(name).ok()?)))
            .collect(),
        home: root,
    };
    let env = PiDriverEnv {
        adapter,
        snapshot: snapshot_services(spawn_and_collect),
        compatibility: Arc::new(|_, _| None),
        log_warning: Arc::new(|_, _| {}),
    };
    Machine {
        folder,
        env,
        resolved,
    }
}

fn default_machine() -> Machine {
    machine(json!([{ "provider": "test", "id": "model" }]), json!({}))
}

async fn create(
    machine: &Machine,
    enabled: bool,
    launch_args: &str,
) -> (ProviderInstance, DriverSnapshot<PiSettings>) {
    let input = ProviderDriverCreateInput {
        instance_id: INSTANCE.to_owned(),
        display_name: Some("My Pi".to_owned()),
        accent_color: Some("#abcdef".to_owned()),
        environment: vec![json!({
            "name": "PI_CODING_AGENT_DIR", "value": "/isolated-pi", "sensitive": false,
        })],
        enabled,
        config: PiSettings {
            binary_path: "custom-pi".to_owned(),
            launch_args: launch_args.to_owned(),
            ..PiSettings::default()
        },
        inference_server_id: None,
    };
    create_pi_provider_instance(PI_FLAVOR, input, machine.env.clone())
        .await
        .expect("instance")
}

async fn workspace(instance: &ProviderInstance, cwd: &str) -> Result<Value, ProviderDriverError> {
    let read = instance.snapshot_for_cwd.as_ref().expect("snapshotForCwd");
    read(cwd).await
}

fn names(snapshot: &Value, field: &str) -> Vec<String> {
    snapshot[field]
        .as_array()
        .expect(field)
        .iter()
        .map(|item| item["name"].as_str().expect("name").to_owned())
        .collect()
}

#[tokio::test]
async fn expands_a_tilde_in_the_pi_binary_path() {
    let machine = default_machine();
    let input = ProviderDriverCreateInput {
        instance_id: INSTANCE.to_owned(),
        display_name: Some("My Pi".to_owned()),
        accent_color: None,
        environment: Vec::new(),
        enabled: true,
        config: PiSettings {
            binary_path: "~/bin/pi".to_owned(),
            ..PiSettings::default()
        },
        inference_server_id: None,
    };
    let (_instance, snapshot) = create_pi_provider_instance(PI_FLAVOR, input, machine.env.clone())
        .await
        .expect("instance");
    snapshot.refresh().await;
    let expected = ortres_paths::expand_home_path("~/bin/pi", &machine.env.adapter.home);
    assert!(
        machine
            .resolved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|command| command == &expected),
        "{expected}"
    );
}

#[tokio::test]
async fn keeps_each_workspaces_skills_and_commands_separate_from_the_machine_catalog() {
    let machine = default_machine();
    let (first_cwd, second_cwd) = (machine.path("first"), machine.path("second"));
    let (instance, snapshot) = create(&machine, true, r#"--approve --skill "extra skill""#).await;
    snapshot.refresh().await;
    let (first, second) = tokio::join!(
        workspace(&instance, &first_cwd),
        workspace(&instance, &second_cwd)
    );
    let (first, second) = (first.expect("first"), second.expect("second"));
    assert_eq!(names(&first, "skills"), ["personal", "first"]);
    assert_eq!(names(&second, "skills"), ["personal", "second"]);
    assert_eq!(names(&first, "slashCommands"), ["compact", "prompt-first"]);
    let machine_snapshot = snapshot_json(&snapshot).await;
    assert_eq!(names(&machine_snapshot, "skills"), ["personal"]);
    assert_eq!(names(&machine_snapshot, "slashCommands"), ["compact"]);
    assert_eq!(first["instanceId"], INSTANCE);
    assert_eq!(first["displayName"], "My Pi");
    assert_eq!(first["accentColor"], "#abcdef");
    assert_eq!(first["models"], machine_snapshot["models"]);
    let launches = machine.launches();
    let in_folder = |launch: &Value, folder: &str| {
        launch["cwd"]
            .as_str()
            .is_some_and(|cwd| std::path::Path::new(cwd).ends_with(folder))
    };
    let workspace_launch = launches
        .iter()
        .find(|launch| in_folder(launch, "first"))
        .expect("workspace launch");
    let args = workspace_launch["args"].as_array().expect("args");
    for arg in ["--approve", "--skill", "extra skill", "--no-session"] {
        assert!(args.contains(&json!(arg)), "{arg}");
    }
    assert_eq!(workspace_launch["agentDir"], "/isolated-pi");
    assert!(
        machine
            .resolved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .all(|command| command == "custom-pi")
    );
    // Every launch is a discovery: none in the server's folder, none left to refresh online.
    assert!(
        launches
            .iter()
            .all(|launch| in_folder(launch, "pi-status-probe")
                || in_folder(launch, "first")
                || in_folder(launch, "second"))
    );
    for folder in ["pi-status-probe", "first"] {
        let discovery = launches
            .iter()
            .find(|launch| {
                in_folder(launch, folder)
                    && launch["args"]
                        .as_array()
                        .is_some_and(|args| args.contains(&json!("--mode")))
            })
            .expect("discovery");
        let offline = discovery["args"]
            .as_array()
            .expect("args")
            .iter()
            .filter(|arg| **arg == "--offline")
            .count();
        assert_eq!(offline, 1, "{folder}");
    }
}

#[tokio::test]
async fn does_not_run_a_disabled_providers_workspace_probe() {
    let machine = default_machine();
    let cwd = machine.path("first");
    let (instance, _snapshot) = create(&machine, false, "").await;
    let read = workspace(&instance, &cwd).await.expect("workspace");
    assert_eq!(read["enabled"], false);
    assert_eq!(read["skills"], json!([]));
    assert!(machine.launches().is_empty());
}

#[tokio::test]
async fn limits_discovered_thinking_defaults_to_the_known_active_model() {
    for known in [true, false] {
        let mut state = json!({ "thinkingLevel": "high" });
        if known {
            state["model"] = json!({ "provider": "test", "id": "model" });
        }
        let machine = machine(
            json!([
                { "provider": "test", "id": "model", "reasoning": true },
                { "provider": "other", "id": "model", "reasoning": true },
                { "provider": "test", "id": "other", "reasoning": true },
            ]),
            state,
        );
        let (_instance, snapshot) = create(&machine, true, "").await;
        snapshot.refresh().await;
        let read = snapshot_json(&snapshot).await;
        let defaults: Vec<(String, Vec<String>)> = read["models"]
            .as_array()
            .expect("models")
            .iter()
            .map(|model| {
                let chosen = model["capabilities"]["optionDescriptors"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|descriptor| descriptor["type"] == "select")
                    .flat_map(|descriptor| descriptor["options"].as_array().into_iter().flatten())
                    .filter(|option| option["isDefault"] == true)
                    .map(|option| option["id"].as_str().expect("id").to_owned())
                    .collect();
                (model["slug"].as_str().expect("slug").to_owned(), chosen)
            })
            .collect();
        let active: Vec<String> = if known {
            vec!["high".to_owned()]
        } else {
            vec![]
        };
        let expected = vec![
            ("default".to_owned(), vec![]),
            ("test/model".to_owned(), active),
            ("other/model".to_owned(), vec![]),
            ("test/other".to_owned(), vec![]),
        ];
        assert_eq!(defaults, expected, "known={known}");
    }
}

#[tokio::test]
async fn fails_command_discovery_instead_of_returning_an_empty_successful_workspace_catalog() {
    let machine = default_machine();
    let failed = machine.path("failed");
    let (instance, snapshot) = create(&machine, true, "").await;
    snapshot.refresh().await;
    let error = workspace(&instance, &failed).await.expect_err("discovery");
    assert_eq!(error.instance_id, INSTANCE);
    assert_eq!(
        names(&snapshot_json(&snapshot).await, "skills"),
        ["personal"]
    );
}

/// A command the user approves, then a message the model fails, against a scripted Pi.
async fn runs_a_whole_turn(
    driver: impl Fn(PiDriverEnv) -> ProviderDriver<PiSettings>,
    config: PiSettings,
) {
    let fake = FakePi::start().await;
    fake.queue_state(json!({
        "sessionFile": FAKE_SESSION_FILE,
        "model": { "provider": "anthropic", "id": "large", "contextWindow": 1_000_000 },
    }));
    let mut machine = default_machine();
    machine.env.adapter.adapter.resolve_spawn = resolve_spawn(&fake, None);
    let workspace = machine.path("work");
    let input = ProviderDriverCreateInput {
        instance_id: "instance".to_owned(),
        display_name: None,
        accent_color: None,
        environment: vec![json!({
            "name": "PI_CODING_AGENT_DIR", "value": "/isolated-pi", "sensitive": false,
        })],
        // An enabled instance also probes Pi, and the fake serves one process.
        enabled: false,
        config,
        inference_server_id: None,
    };
    let driver = driver(machine.env.clone());
    let instance = (driver.create)(input).await.expect("instance");
    let model = || selection(PI_INHERIT_MODEL_SLUG, &[]);
    let adapter = &*instance.orchestration_adapter;
    let mut session = WireSession::open_in(
        adapter,
        json!(workspace),
        "approval-required",
        model(),
        None,
    )
    .await
    .expect("session");
    assert_eq!(fake.last_spawn().env["PI_CODING_AGENT_DIR"], "/isolated-pi");

    session.start(1, model()).await;
    fake.take_request("prompt").await;
    fake.queue_stats(json!({
        "contextUsage": { "tokens": 50_791, "contextWindow": 1_000_000 },
    }));
    fake.acknowledge_prompt();
    fake.emit(json!({ "type": "agent_start" }));
    fake.emit(json!({
        "type": "tool_execution_start",
        "toolCallId": "shell-call",
        "toolName": "bash",
        "args": { "command": "echo hello" },
    }));
    fake.confirm("ui-approve", "Run echo hello?");
    let mut events = session.accept_approval().await;
    let answer = fake.take_request("extension_ui_response").await;
    assert_eq!(answer["id"], "ui-approve");
    assert_eq!(answer["confirmed"], true);
    fake.emit(json!({
        "type": "tool_execution_end",
        "toolCallId": "shell-call",
        "toolName": "bash",
        "result": {
            "content": [{ "type": "text", "text": "hello" }],
            "structuredContent": { "exit_code": 0 },
        },
        "isError": false,
    }));
    fake.emit(json!({ "type": "message_start", "message": { "role": "assistant" } }));
    fake.emit(json!({
        "type": "message_update",
        "usage": {
            "input": 6,
            "cacheRead": 40_101,
            "cacheWrite": 10_561,
            "output": 123,
            "totalTokens": 50_791,
        },
        "assistantMessageEvent": { "type": "text_delta", "contentIndex": 0, "delta": "Done." },
    }));
    fake.emit(json!({ "type": "agent_settled" }));
    events.extend(session.collect_turn().await);
    assert_eq!(events.last().unwrap()["status"], "completed");
    let command = last_item(&events, "command_execution");
    assert_eq!(command["status"], "completed");
    assert_eq!(command["input"], "echo hello");
    assert_eq!(command["output"], "hello");
    assert_eq!(last_item(&events, "assistant_message")["text"], "Done.");
    let usage = &last_turn(&events)["tokenUsage"];
    assert_eq!(usage["inputTokens"], 50_668);
    assert_eq!(usage["cachedInputTokens"], 40_101);

    session.start(2, model()).await;
    fake.take_request("prompt").await;
    fake.acknowledge_prompt();
    fake.emit(json!({ "type": "agent_start" }));
    fake.emit(json!({
        "type": "message_end",
        "message": {
            "role": "assistant", "stopReason": "error", "errorMessage": "Rate limited",
        },
    }));
    fake.emit(json!({ "type": "agent_settled" }));
    let failed = session.collect_turn().await.pop().unwrap();
    assert_eq!(failed["status"], "failed");
    assert_eq!(failed["failure"]["message"], "Rate limited");
}

#[tokio::test]
async fn runs_a_whole_turn_through_the_adapter_of_the_pi_driver() {
    runs_a_whole_turn(
        |env| create_pi_driver(PI_FLAVOR, env),
        PiSettings::default(),
    )
    .await;
}

#[tokio::test]
async fn runs_a_whole_turn_through_the_adapter_of_the_omp_driver() {
    runs_a_whole_turn(omp_driver, default_omp_config()).await;
}
