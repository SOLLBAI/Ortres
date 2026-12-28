#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(clippy::result_large_err)]

//! The cases of `AcpRegistryProbe.test.ts` that start an agent process, and the lifetime of that
//! process. Every case of `auth.test.ts` replaces the runtime and is ported with `server_auth`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pretty_assertions::assert_eq;

use super::*;
use crate::acp_connection::tests::within;
use crate::provider_acp_registry::server_acp_registry_support::AcpRegistryError;
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::{
    AcpSpawnInput, ResolvedAcpRegistryAgent,
};
use crate::provider_acp_registry::server_probe::PROBE_TIMEOUT_MS;
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::{
    AcpRegistryCatalog, AcpRegistryConfigurationProbeInput, AcpRegistryProbeServices,
    probe_acp_registry_configuration,
};
use crate::provider_acp_registry::server_probe::management_timeout::{
    list_acp_registry_sessions, logout_acp_registry,
};
use crate::provider_acp_registry::server_text_generation::make_acp_registry_text_generation;
use crate::provider_core::server_text_generation_operations::GitBranchNames;
use crate::provider_core::server_text_generation_prompts::prompt_from_message_input::ThreadTitlePromptInput;
use crate::provider_options::ModelSelection;
use crate::server_acp_session_runtime::runtime::tests::{host, result, update};
use crate::settings::AcpRegistrySettings;

const SESSION: &str = "mock-session-1";

/// An agent process that answers by method, and by `"answer"` when it gets an answer itself.
/// `"$ID"` stands for the id of the request. It writes its process id, its arguments, a file named
/// by the last one, and every line it reads to a log. It never ends by itself.
struct Agent {
    folder: tempfile::TempDir,
    spawn: AcpSpawnInput,
}

const NODE_AGENT: &str = r#"
const fs = require("fs");
const log = (text) => fs.appendFileSync(LOG, text + "\n");
const args = process.argv.slice(2);
log("pid " + process.pid);
for (const arg of args) log("arg " + arg);
if (args.length > 0 && fs.existsSync(args.at(-1))) log("file " + fs.readFileSync(args.at(-1), "utf8"));
require("readline").createInterface({ input: process.stdin }).on("line", (line) => {
  log(line);
  const { id, method = "answer" } = JSON.parse(line);
  if (REPLIES[method]) process.stdout.write(REPLIES[method].replaceAll('"$ID"', String(id)));
});
setInterval(() => {}, 1000);
"#;

const SH_AGENT: &str = r#"
log() { printf '%s\n' "$1" >> 'LOG'; }
log "pid $$"
for arg in "$@"; do log "arg $arg"; last=$arg; done
if [ -f "$last" ]; then log "file $(cat "$last")"; fi
while read -r line; do
  log "$line"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
REPLIES
  esac
done
exec sleep 600
"#;

impl Agent {
    fn new(replies: &[(&str, Vec<Value>)]) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let log = folder.path().join("agent.log");
        let texts = replies.iter().map(|(method, frames)| {
            let text: String = frames.iter().map(|frame| format!("{frame}\n")).collect();
            (*method, text)
        });
        let (command, script) = if cfg!(windows) {
            let replies: HashMap<&str, String> = texts.collect();
            let script = NODE_AGENT
                .replace("LOG", &json!(log).to_string())
                .replace("REPLIES", &json!(replies).to_string());
            ("node", script)
        } else {
            let cases: String = texts
                .map(|(method, text)| {
                    let pattern = match method {
                        "answer" => "\"result\":".to_owned(),
                        _ => format!("\"method\":\"{method}\""),
                    };
                    format!(
                        "*'{pattern}'*) printf '%s' '{text}' | sed \"s/\\\"[$]ID\\\"/$id/g\";;\n"
                    )
                })
                .collect();
            let script = SH_AGENT
                .replace("LOG", &log.to_string_lossy())
                .replace("REPLIES", &cases);
            ("sh", script)
        };
        let path = folder.path().join("agent.cjs");
        std::fs::write(&path, script).unwrap();
        let spawn = AcpSpawnInput {
            command: command.to_owned(),
            args: vec![path.to_string_lossy().into_owned()],
            cwd: std::env::temp_dir().to_string_lossy().into_owned(),
            env: None,
            extend_env: None,
            shell: Some(false),
        };
        Self { folder, spawn }
    }

    fn log(&self) -> Vec<String> {
        let log = std::fs::read_to_string(self.folder.path().join("agent.log"));
        log.unwrap_or_default().lines().map(str::to_owned).collect()
    }

    /// The values of the log lines that start with `kind`.
    fn logged(&self, kind: &str) -> Vec<String> {
        let log = self.log();
        let values = log.iter().filter_map(|line| line.strip_prefix(kind));
        values.map(|value| value.trim().to_owned()).collect()
    }

    /// The params of the requests with `method`.
    fn requests(&self, method: &str) -> Vec<Value> {
        self.log()
            .iter()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|request| request["method"] == method)
            .map(|mut request| request["params"].take())
            .collect()
    }

    /// Waits until the agent has got a request with `method`.
    async fn got(&self, method: &str) {
        within(async {
            while self.requests(method).is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await;
    }

    fn pid(&self) -> String {
        self.logged("pid ").pop().unwrap()
    }

    async fn ended(&self) {
        let pid = self.pid();
        within(async {
            while is_running(&pid) {
                tokio::task::yield_now().await;
            }
        })
        .await;
    }
}

fn is_running(pid: &str) -> bool {
    if cfg!(windows) {
        let filter = format!("PID eq {pid}");
        let listed = std::process::Command::new("tasklist")
            .args(["/NH", "/FO", "CSV", "/FI", &filter])
            .output()
            .unwrap();
        String::from_utf8_lossy(&listed.stdout).contains(&format!("\"{pid}\""))
    } else {
        let probed = std::process::Command::new("sh")
            .args(["-c", "kill -0 \"$1\" 2>/dev/null", "alive", pid])
            .status();
        probed.unwrap().success()
    }
}

struct OneAgent(AcpSpawnInput);

impl AcpRegistryCatalog for OneAgent {
    fn resolve<'a>(
        &'a self,
        settings: &'a AcpRegistrySettings,
        _cwd: &'a str,
        environment: &'a HashMap<String, String>,
    ) -> BoxFuture<'a, Result<ResolvedAcpRegistryAgent, AcpRegistryError>> {
        let resolved = if environment.contains_key("FAIL_RESOLUTION") {
            Err(AcpRegistryError {
                reason: "runner_unavailable".to_owned(),
                detail: "private provider failure".to_owned(),
            })
        } else {
            let mut spawn = self.0.clone();
            spawn.args.extend(settings.command_args.iter().cloned());
            Ok(ResolvedAcpRegistryAgent {
                agent: None,
                distribution: "local".to_owned(),
                spawn,
            })
        };
        ready(resolved).boxed()
    }
}

fn services(agent: &Agent) -> AcpRegistryProbeServices {
    AcpRegistryProbeServices {
        catalog: Arc::new(OneAgent(agent.spawn.clone())),
        runtimes: Arc::new(AcpRegistryRuntimes::new(host())),
        runtime_coordinator: None,
        has_pty: false,
    }
}

fn input() -> AcpRegistryConfigurationProbeInput {
    AcpRegistryConfigurationProbeInput {
        instance_id: "acpRegistry_codex".to_owned(),
        settings: AcpRegistrySettings {
            agent_id: "mock-agent".to_owned(),
            ..AcpRegistrySettings::default()
        },
        cwd: std::env::temp_dir().to_string_lossy().into_owned(),
        environment: HashMap::new(),
        model_discovery: None,
    }
}

fn answer(result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": "$ID", "result": result })
}

fn refusal(code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": "$ID", "error": { "code": code, "message": message } })
}

fn initialized() -> (&'static str, Vec<Value>) {
    let answered = answer(json!({
        "protocolVersion": 1,
        "agentCapabilities": {
            "loadSession": true,
            "auth": { "logout": {} },
            "sessionCapabilities": { "list": {}, "resume": {}, "delete": {} },
        },
        "authMethods": [{ "id": "mock-login", "name": "Mock login" }],
    }));
    ("initialize", vec![answered])
}

fn model_options() -> Value {
    json!([{
        "id": "model",
        "name": "Model",
        "category": "model",
        "type": "select",
        "currentValue": "default",
        "options": [
            { "value": "default", "name": "Auto" },
            { "value": "composer-2", "name": "Composer 2" },
        ],
    }])
}

fn opened(config_options: Value) -> (&'static str, Vec<Value>) {
    let mut session = json!({ "sessionId": SESSION });
    if !config_options.is_null() {
        session["configOptions"] = config_options;
    }
    ("session/new", vec![answer(session)])
}

// AcpRegistryProbe.test.ts:362
#[tokio::test]
async fn lists_native_sessions_and_logs_out_through_generic_acp_lifecycle_methods() {
    let listed = json!({ "sessions": [{ "sessionId": SESSION, "cwd": "/work" }] });
    let agent = Agent::new(&[
        initialized(),
        ("session/list", vec![answer(listed)]),
        ("logout", vec![answer(json!({}))]),
    ]);
    let services = services(&agent);
    let input = input();
    let listed = within(list_acp_registry_sessions(&services, &input, None)).await;
    let listed = json!(listed.unwrap());
    assert_eq!(listed["canLoad"], true);
    assert_eq!(listed["canResume"], true);
    assert_eq!(listed["nextCursor"], Value::Null);
    let sessions = listed["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["sessionId"], SESSION);
    assert_eq!(sessions[0]["cwd"], "/work");
    agent.ended().await;
    let logged_out = within(logout_acp_registry(&services, &input)).await;
    assert!(logged_out.is_ok());
    assert_eq!(agent.requests("logout").len(), 1);
    assert_eq!(agent.requests("session/new"), Vec::<Value>::new());
    agent.ended().await;
}

// AcpRegistryProbe.test.ts:419 "succeeds" and "fails"
#[tokio::test]
async fn deletes_its_health_probe_session_when_deletion_is_advertised() {
    for deleted in [answer(json!({})), refusal(-32603, "Could not delete")] {
        let agent = Agent::new(&[
            initialized(),
            opened(model_options()),
            ("session/delete", vec![deleted]),
        ]);
        let (services, input) = (services(&agent), input());
        let probed = probe_acp_registry_configuration(&services, &input);
        let probed = within(probed).await.unwrap().probe;
        assert!(probed.ready);
        assert!(probed.session_management.can_delete);
        assert_eq!(
            agent.requests("session/delete"),
            [json!({ "sessionId": SESSION })]
        );
        let initialize = &agent.requests("initialize")[0];
        assert_eq!(
            initialize["clientInfo"],
            json!({ "name": "t3-code-provider-test", "version": "0.0.0" })
        );
        let capabilities = &initialize["clientCapabilities"];
        assert_eq!(capabilities["elicitation"], json!({ "url": {} }));
        assert_eq!(capabilities["auth"], json!({ "terminal": false }));
        agent.ended().await;
    }
}

// AcpRegistryProbe.test.ts:475
#[tokio::test]
async fn keeps_deepseek_harness_probe_history_in_a_temporary_directory() {
    let agent = Agent::new(&[initialized(), opened(model_options())]);
    let user_patch = agent.folder.path().join("user-patch.json");
    std::fs::write(&user_patch, "[]").unwrap();
    let user_patch = user_patch.to_string_lossy().into_owned();
    let args = ["--profile", "acp", "--patch", &user_patch].map(str::to_owned);
    let mut input = input();
    input.settings = AcpRegistrySettings {
        source: "local".to_owned(),
        command_path: "dsh".to_owned(),
        command_args: args.to_vec(),
        ..AcpRegistrySettings::default()
    };
    let probed = within(probe_acp_registry_configuration(&services(&agent), &input)).await;
    let probed = probed.unwrap().probe;
    assert!(probed.ready);
    assert!(!probed.models.is_empty());

    let mut launched = agent.logged("arg ");
    let patch_path = PathBuf::from(launched.pop().unwrap());
    assert_eq!(launched.pop().as_deref(), Some("--patch"));
    assert_eq!(launched, args);
    let directory: &Path = patch_path.parent().unwrap();
    let patch: Value = serde_json::from_str(&agent.logged("file ")[0]).unwrap();
    assert_eq!(
        patch,
        json!([
            {
                "id": "session-persistence-jsonl",
                "config": { "root": directory.join("sessions") },
            },
            { "id": "session-projection-cache", "disabled": true },
        ])
    );
    assert!(!directory.exists());
}

// AcpRegistryProbe.test.ts:536, its five cases
#[tokio::test]
async fn generates_text_and_deletes_its_session() {
    for (model, omit_model_options, custom_models, writes) in [
        ("default", false, vec![], 0),
        ("composer-2", false, vec![], 1),
        ("retired-model", false, vec![], 0),
        ("composer-2", true, vec![], 0),
        ("custom-model", false, vec![json!("custom-model")], 1),
    ] {
        let options = if omit_model_options {
            Value::Null
        } else {
            model_options()
        };
        let reply = update(
            SESSION,
            json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {
                    "type": "text",
                    "text": "{\"title\":\"Migrate Sessions to Postgres\"}",
                },
            }),
        );
        let agent = Agent::new(&[
            initialized(),
            opened(options),
            (
                "session/set_config_option",
                vec![answer(json!({ "configOptions": model_options() }))],
            ),
            (
                "session/prompt",
                vec![reply, answer(json!({ "stopReason": "end_turn" }))],
            ),
            ("session/delete", vec![answer(json!({}))]),
        ]);
        let mut input = input();
        input.settings.custom_models = custom_models;
        let selection = |model: &str| ModelSelection {
            instance_id: input.instance_id.clone(),
            model: model.to_owned(),
            options: None,
        };
        let title = |message: &str| ThreadTitlePromptInput {
            linked_context: None,
            message: message.to_owned(),
            project_title: None,
            previous_title: None,
            fork_source: None,
            attachments: None,
            instructions: None,
        };
        let text_generation = make_acp_registry_text_generation(
            services(&agent),
            input.clone(),
            Arc::new(GitBranchNames),
        );
        let generated = within(text_generation.generate_thread_title(
            ".",
            &selection(model),
            title("Move session storage from Redis to Postgres"),
        ))
        .await;
        assert_eq!(generated.unwrap().title, "Migrate Sessions to Postgres");

        let mut failing = input.clone();
        let fail = ("FAIL_RESOLUTION".to_owned(), "1".to_owned());
        failing.environment.extend([fail]);
        let text_generation =
            make_acp_registry_text_generation(services(&agent), failing, Arc::new(GitBranchNames));
        let failure = within(text_generation.generate_thread_title(
            ".",
            &selection("default"),
            title("Generate a title"),
        ))
        .await;
        assert_eq!(
            failure.unwrap_err().detail,
            "The ACP text generation request failed."
        );
        assert_eq!(agent.requests("session/set_config_option").len(), writes);
        assert_eq!(agent.requests("session/set_model").len(), 0);
        assert_eq!(
            agent.requests("session/delete"),
            [json!({ "sessionId": SESSION })]
        );
    }
}

#[tokio::test]
async fn a_probe_reports_that_a_sign_in_is_needed_and_does_not_sign_in() {
    let refused = refusal(-32000, "Authentication required");
    let agent = Agent::new(&[
        initialized(),
        ("session/new", vec![refused]),
        ("authenticate", vec![answer(json!({}))]),
    ]);
    let mut input = input();
    input.settings.auth_method_id = "mock-login".to_owned();
    let probed = within(probe_acp_registry_configuration(&services(&agent), &input)).await;
    let error = probed.unwrap_err();
    assert_eq!(error.reason, "authentication_failed");
    assert_eq!(error.auth_methods.unwrap()[0].id, "mock-login");
    let cause = error.cause.unwrap();
    assert_eq!(cause["name"], "AcpRequestError");
    assert_eq!(cause["cause"]["code"], -32000);
    assert_eq!(agent.requests("authenticate"), Vec::<Value>::new());
}

#[tokio::test]
async fn a_sign_in_authenticates_once_the_user_agreed_to_the_page() {
    let elicitation = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "elicitation/create",
        "params": {
            "mode": "url",
            "url": "https://example.com/login",
            "elicitationId": "consent",
            "requestId": "login",
            "message": "Sign in",
        },
    });
    let agent = Agent::new(&[
        initialized(),
        ("authenticate", vec![elicitation]),
        // The second request of the connection, after `initialize`.
        ("answer", vec![result(1, json!({}))]),
        opened(Value::Null),
        ("logout", vec![answer(json!({}))]),
    ]);
    let runtimes: Arc<dyn AcpAuthRuntimeFactory> = Arc::new(AcpRegistryRuntimes::new(host()));
    let runtime = within(runtimes.build(AcpSessionRuntimeOptions {
        spawn: agent.spawn.clone(),
        cwd: agent.spawn.cwd.clone(),
        client_capabilities: json!({ "elicitation": { "url": {} } }),
        client_name: "t3-code-provider-auth",
        client_version: "0.0.0",
        authenticate_on_auth_required: false,
        auth_method_id: None,
        on_initialized: None,
    }))
    .await
    .unwrap();
    runtime.handle_elicitation(Arc::new(|request| {
        assert_eq!(request["url"], "https://example.com/login");
        ready(json!({ "action": "accept" })).boxed()
    }));
    let signed_in = runtime.authenticate("mock-login").unwrap();
    assert_eq!(within(signed_in).await, Ok(()));
    let started = within(runtime.start()).await.unwrap();
    assert_eq!(started.session_id, SESSION);
    assert_eq!(within(runtime.logout()).await, Ok(()));
    assert_eq!(
        agent.requests("authenticate"),
        [json!({ "methodId": "mock-login" })]
    );
    let client = &agent.requests("initialize")[0]["clientInfo"]["name"];
    assert_eq!(client, "t3-code-provider-auth");
    let accepted = |line: &String| line.contains("\"action\":\"accept\"");
    assert!(agent.log().iter().any(accepted));
    assert!(is_running(&agent.pid()));
    within(runtime.close()).await;
    agent.ended().await;
}

#[tokio::test]
async fn a_probe_that_runs_out_of_time_leaves_no_child() {
    let agent = Agent::new(&[]);
    let services = services(&agent);
    let probing =
        tokio::spawn(async move { probe_acp_registry_configuration(&services, &input()).await });
    agent.got("initialize").await;
    assert!(is_running(&agent.pid()));
    tokio::time::pause();
    tokio::time::advance(Duration::from_millis(PROBE_TIMEOUT_MS)).await;
    tokio::time::resume();
    let error = within(probing).await.unwrap().unwrap_err();
    assert_eq!(error.reason, "probe_failed");
    assert!(
        error.message.contains("within 60 seconds"),
        "{}",
        error.message
    );
    agent.ended().await;
}

#[tokio::test]
async fn a_probe_that_is_dropped_leaves_no_child() {
    let agent = Agent::new(&[]);
    let services = services(&agent);
    let input = input();
    let probing = probe_acp_registry_configuration(&services, &input);
    tokio::select! {
        _ = probing => panic!("the agent never answers"),
        () = agent.got("initialize") => {}
    }
    agent.ended().await;
}
