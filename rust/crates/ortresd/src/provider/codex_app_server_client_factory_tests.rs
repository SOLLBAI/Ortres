use std::pin::Pin;
use std::sync::atomic::{AtomicI64, Ordering};

use ortres_provider::codex_app_server::protocol::CodexAppServerProtocolLogEvent;
use ortres_shared::agent_scope::{AgentScope, AgentScopeCommand};
use pretty_assertions::assert_eq;

use super::*;

type Writes = Arc<Mutex<Vec<(Value, Option<String>)>>>;

fn recording_logger() -> (EventNdjsonLogger, Writes) {
    let writes = Writes::default();
    let logger = EventNdjsonLogger {
        file_path: "/tmp/events.log".to_owned(),
        write: {
            let writes = Arc::clone(&writes);
            Arc::new(move |event, thread_id| {
                writes.lock().unwrap().push((event, thread_id));
                Box::pin(ready(()))
            })
        },
        close: Arc::new(|| Box::pin(ready(()))),
    };
    (logger, writes)
}

async fn log(
    logger: &CodexAppServerProtocolLogger,
    direction: CodexAppServerProtocolLogDirection,
    stage: CodexAppServerProtocolLogStage,
    payload: Value,
) {
    logger(CodexAppServerProtocolLogEvent {
        direction,
        stage,
        payload,
    })
    .await;
}

fn thread_ids(writes: &Writes) -> Vec<Option<String>> {
    writes
        .lock()
        .unwrap()
        .drain(..)
        .map(|(_, thread_id)| thread_id)
        .collect()
}

fn some(thread_id: &str) -> Option<String> {
    Some(thread_id.to_owned())
}

// apps/server/src/orchestration-v2/Adapters/CodexAdapterV2.test.ts:363
#[tokio::test]
async fn logs_decoded_app_server_frames_once_with_credentials_redacted() {
    use CodexAppServerProtocolLogDirection::{Incoming, Outgoing};
    use CodexAppServerProtocolLogStage::{Decoded, Raw};

    let (native, writes) = recording_logger();
    let logger =
        make_codex_app_server_protocol_logger(Some(native), "provider-session-1".to_owned())
            .unwrap();
    for (id, app_thread_id, native_thread_id) in
        [(1, "thread-1", "native-1"), (2, "thread-2", "native-2")]
    {
        let params =
            json!({ "config": { "shell_environment_policy.set.ORTRES_THREAD_ID": app_thread_id } });
        let start = json!({ "id": id, "method": "thread/start", "params": params });
        log(&logger, Outgoing, Decoded, start).await;
        let started = json!({ "id": id, "result": { "thread": { "id": native_thread_id } } });
        log(&logger, Incoming, Decoded, started).await;
    }
    let turn = json!({ "id": 3, "method": "turn/start", "params": { "threadId": "native-2" } });
    log(&logger, Outgoing, Decoded, turn).await;
    let started = json!({ "id": 3, "result": { "turn": { "id": "turn-2" } } });
    log(&logger, Incoming, Decoded, started).await;
    let initialized = json!({ "id": 4, "result": { "userAgent": "codex/1.0.0" } });
    log(&logger, Incoming, Decoded, initialized).await;
    assert_eq!(
        thread_ids(&writes),
        [
            some("thread-1"),
            some("thread-1"),
            some("thread-2"),
            some("thread-2"),
            some("thread-2"),
            some("thread-2"),
            None,
        ]
    );

    let event = |authorization: &str| {
        json!({
            "method": "thread/event",
            "params": {
                "threadId": "native-1",
                "id": "evt-1",
                "http_headers": { "Authorization": authorization },
                "usage": { "inputTokens": 12, "outputTokens": 8, "totalTokens": 20 },
            },
        })
    };
    log(
        &logger,
        Incoming,
        Decoded,
        event("Bearer secret-codex-token"),
    )
    .await;
    let raw = "{\"method\":\"thread/event\",\"params\":{\"http_headers\":{\"Authorization\":\"Bearer secret-codex-token\"}}}\n";
    log(&logger, Incoming, Raw, json!(raw)).await;
    assert_eq!(
        *writes.lock().unwrap(),
        [(
            json!({
                "provider": "codex",
                "protocol": "codex.app-server",
                "kind": "protocol",
                "providerSessionId": "provider-session-1",
                "event": {
                    "direction": "incoming",
                    "stage": "decoded",
                    "payload": event("[REDACTED]"),
                },
            }),
            some("thread-1"),
        )]
    );
}

#[test]
fn routes_subagent_threads_and_server_requests_to_their_thread() {
    use CodexAppServerProtocolLogDirection::{Incoming, Outgoing};

    let mut router = CodexProtocolThreadRouter::default();
    let resumed = json!({
        "id": 1,
        "method": "thread/resume",
        "params": {
            "threadId": "native-1",
            "config": { "shell_environment_policy.set.ORTRES_THREAD_ID": "thread-1" },
        },
    });
    assert_eq!(router.route(Outgoing, &resumed), some("thread-1"));
    let response = json!({ "id": 1, "result": { "thread": { "id": "native-1" } } });
    assert_eq!(router.route(Incoming, &response), some("thread-1"));
    assert_eq!(router.route(Incoming, &response), None);

    let source = json!({ "subAgent": { "thread_spawn": { "parent_thread_id": "native-1" } } });
    let child = json!({
        "method": "thread/started",
        "params": { "threadId": null, "thread": { "id": "native-child", "source": source } },
    });
    assert_eq!(router.route(Incoming, &child), some("thread-1"));
    // A server request and a client request may share an id.
    let approval = json!({
        "id": 9,
        "method": "item/tool/requestUserInput",
        "params": { "threadId": "native-child" },
    });
    assert_eq!(router.route(Incoming, &approval), some("thread-1"));
    assert_eq!(
        router.route(Incoming, &json!({ "id": 9, "result": {} })),
        None
    );
    assert_eq!(
        router.route(Outgoing, &json!({ "id": 9, "result": {} })),
        some("thread-1")
    );
    let unknown = json!({ "method": "turn/started", "params": { "threadId": "native-9" } });
    assert_eq!(router.route(Incoming, &unknown), None);
}

#[test]
fn redacts_credentials_nested_in_json_text() {
    let nested = json!({ "api_key": "k", "note": "BEARER \t x", "keep": "Bearer" }).to_string();
    let redacted = redact_codex_protocol_value(json!([
        { "accessToken": 1, "Client-Secret": {}, "tokens": 2 },
        format!(" {nested} "),
        "{not json}",
        "Bearer",
        null,
    ]));
    assert_eq!(
        redacted[0],
        json!({
            "accessToken": "[REDACTED]", "Client-Secret": "[REDACTED]", "tokens": 2,
        })
    );
    assert_eq!(
        serde_json::from_str::<Value>(redacted[1].as_str().unwrap()).unwrap(),
        json!({ "api_key": "[REDACTED]", "note": "[REDACTED]", "keep": "Bearer" })
    );
    assert_eq!(redacted[2], "{not json}");
    assert_eq!(redacted[3], "Bearer");
    assert_eq!(redacted[4], Value::Null);
}

fn open_input(binary_path: String) -> CodexAppServerOpenInput {
    CodexAppServerOpenInput {
        instance_id: "codex".to_owned(),
        thread_id: "thread-codex-agent".to_owned(),
        provider_session_id: "session-codex-agent".to_owned(),
        runtime_policy: serde_json::from_value(json!({
            "runtimeMode": "full-access",
            "interactionMode": "default",
            "cwd": null,
        }))
        .unwrap(),
        settings: CodexAppServerSettings {
            binary_path,
            ..CodexAppServerSettings::default()
        },
        environment: HashMap::new(),
        gateway: None,
    }
}

fn factory(running_agents: &Arc<AtomicI64>) -> LayerAppServerClientFactory {
    let running_agents = Arc::clone(running_agents);
    LayerAppServerClientFactory {
        native_event_logger: None,
        agent_scope: Arc::new(AgentScope),
        track_agent: Box::new(move || {
            running_agents.fetch_add(1, Ordering::SeqCst);
            let running_agents = Arc::clone(&running_agents);
            Box::new(move || {
                running_agents.fetch_sub(1, Ordering::SeqCst);
            })
        }),
    }
}

// apps/server/src/orchestration-v2/Adapters/CodexAdapterV2.test.ts:1143. The process is this test
// program, which refuses the app-server arguments and exits; the count follows the session.
#[tokio::test]
async fn counts_the_app_server_as_a_running_agent_until_its_session_closes() {
    let running_agents = Arc::new(AtomicI64::new(0));
    let factory = factory(&running_agents);
    let binary = std::env::current_exe().unwrap();
    let session = factory
        .open(open_input(binary.to_string_lossy().into_owned()))
        .await
        .unwrap();
    assert_eq!(running_agents.load(Ordering::SeqCst), 1);
    let error = session.client.await_termination().await;
    assert_eq!(running_agents.load(Ordering::SeqCst), 1, "{error}");
    session.close().await;
    assert_eq!(running_agents.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_missing_binary_fails_the_open_without_counting_an_agent() {
    let running_agents = Arc::new(AtomicI64::new(0));
    let directory = tempfile::tempdir().unwrap();
    let missing = directory.path().join("codex.exe");
    let result = factory(&running_agents)
        .open(open_input(missing.to_string_lossy().into_owned()))
        .await;
    let Err(ProviderAdapterV2Error::OpenSession {
        driver,
        provider_session_id,
        cause: Some(cause),
        ..
    }) = result
    else {
        panic!("Expected the open to fail");
    };
    assert_eq!(
        (driver.as_str(), provider_session_id.as_str()),
        ("codex", "session-codex-agent")
    );
    assert_eq!(cause["_tag"], "PlatformError");
    assert_eq!(cause["reason"]["_tag"], "NotFound");
    assert_eq!(running_agents.load(Ordering::SeqCst), 0);
}

type WrapCall = (String, Option<String>, Option<bool>);

/// Records `wrap` and puts `scope` in front of the command.
#[derive(Default)]
struct RecordingScope(Mutex<Vec<WrapCall>>);

impl AgentScopeShape for RecordingScope {
    fn wrap(
        &self,
        command: String,
        args: Vec<String>,
        name: String,
        thread_id: Option<String>,
        _env: Option<HashMap<String, String>>,
        _survives_restart: Option<bool>,
        shared: Option<bool>,
    ) -> Pin<Box<dyn Future<Output = AgentScopeCommand> + Send>> {
        self.0.lock().unwrap().push((name, thread_id, shared));
        Box::pin(ready(AgentScopeCommand {
            command: "/bin/scope".to_owned(),
            args: std::iter::once(command).chain(args).collect(),
            unit: None,
        }))
    }

    fn oom_killed(&self, _thread_id: String) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        Box::pin(ready(false))
    }

    fn stop(&self, _unit: String) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(ready(()))
    }

    fn kill(&self, _thread_id: String) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        Box::pin(ready(false))
    }

    fn clear(&self, _thread_id: String) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(ready(()))
    }
}

// The launch of apps/server/src/process/agentScope.test.ts:195, whose scope is shared by threads.
#[tokio::test]
async fn starts_codex_in_a_shared_scope_with_the_instance_and_gateway_environment() {
    let scope = Arc::new(RecordingScope::default());
    let factory = LayerAppServerClientFactory {
        native_event_logger: None,
        agent_scope: Arc::clone(&scope) as Arc<dyn AgentScopeShape>,
        track_agent: Box::new(|| Box::new(|| {})),
    };
    let mut input = open_input(String::new());
    input.settings.home_path = "/codex-home".to_owned();
    input.settings.launch_args = "--enable a".to_owned();
    input.environment = HashMap::from([
        ("CODEX_HOME".to_owned(), "/other".to_owned()),
        ("T3_INFERENCE_TOKEN".to_owned(), "old".to_owned()),
    ]);
    input.gateway = Some(CodexGatewayLaunch {
        args: vec!["-c".to_owned(), "model_provider=\"t3\"".to_owned()],
        environment: vec![("T3_INFERENCE_TOKEN".to_owned(), "new".to_owned())],
    });
    let command = factory.spawn_command(&input).await;
    assert_eq!(command.force_kill_after, Some(Duration::from_secs(2)));
    assert!(!command.extend_env);
    assert_eq!(command.args[0], "codex");
    let expected_args = [
        "app-server",
        "-c",
        "thread_unload_delay_secs=0",
        "--enable",
        "a",
        "-c",
        "model_provider=\"t3\"",
    ];
    assert_eq!(command.args[1..], expected_args);
    let env: HashMap<String, String> = command.env.unwrap().into_iter().collect();
    let expected_env = [
        ("CODEX_INTERNAL_ORIGINATOR_OVERRIDE", "Ortres"),
        ("CODEX_HOME", "/codex-home"),
        ("T3_INFERENCE_TOKEN", "new"),
    ];
    assert_eq!(
        env,
        expected_env
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .into()
    );
    assert_eq!(
        *scope.0.lock().unwrap(),
        [("codex".to_owned(), some("thread-codex-agent"), Some(true))]
    );
}

// apps/server/src/orchestration-v2/Adapters/CodexAdapterV2.test.ts:14113
#[cfg(unix)]
#[tokio::test]
async fn stops_an_app_server_that_ignores_sigterm_within_its_kill_deadline() {
    use tokio::io::AsyncBufReadExt as _;

    let command = make_codex_app_server_spawn_command(
        &AgentScope,
        CodexAppServerSpawnCommandInput {
            command: "/bin/sh".to_owned(),
            args: vec![
                "-c".to_owned(),
                "trap '' TERM; echo ready; while :; do sleep 1; done".to_owned(),
            ],
            ..CodexAppServerSpawnCommandInput::default()
        },
    )
    .await;
    let child = spawn_child(&command).unwrap();
    // Stop it only once its SIGTERM trap is set; an early exit would pass without testing it.
    let mut lines = tokio::io::BufReader::new(child.stdout.unwrap()).lines();
    assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("ready"));
    tokio::time::timeout(Duration::from_secs(10), child.scope.close())
        .await
        .expect("the app-server was stopped by its own kill deadline");
    assert!(!child.scope.is_running());
}
