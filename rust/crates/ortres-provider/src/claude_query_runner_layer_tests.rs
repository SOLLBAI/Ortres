use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use futures::StreamExt as _;
use ortres_shared::agent_scope::AgentScope;
use pretty_assertions::assert_eq;
use tokio::sync::Notify;

use super::*;
use crate::claude_query_runner::CloseFuture;
use crate::claude_query_runner_session::{ClaudePermissionRule, ClaudePermissionRuleBehavior};
use crate::claude_session::{ClaudeExitReport, ClaudeInbound, ClaudeTransport, TransportFuture};
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};

const FORK_SESSION_ID: &str = "11111111-1111-4111-8111-111111111111";

/// A CLI of one attempt: what it answers to a frame, by attempt and frame.
type Script = Arc<dyn Fn(usize, &Value) -> Vec<Value> + Send + Sync>;

#[derive(Default)]
struct Seen {
    spawned: Vec<ClaudeSpawnOptions>,
    /// The frames each attempt read.
    written: Vec<Vec<Value>>,
    /// `kill`, `close` and `drop`, with their attempt.
    ends: Vec<(usize, &'static str)>,
    warnings: Vec<(String, Value)>,
    logged: Vec<Value>,
}

struct FakeCli {
    attempt: usize,
    seen: Arc<Mutex<Seen>>,
    script: Script,
    stdout: VecDeque<Value>,
    /// How long the CLI takes to boot.
    boot: Duration,
    /// A killed CLI exits.
    exits: bool,
}

impl ClaudeTransport for FakeCli {
    fn write_line<'a>(&'a mut self, line: &'a str) -> TransportFuture<'a, ()> {
        Box::pin(async move {
            let frame: Value = serde_json::from_str(line).unwrap();
            self.seen.lock().unwrap().written[self.attempt].push(frame.clone());
            self.stdout.extend((self.script)(self.attempt, &frame));
            Ok(())
        })
    }

    fn next_line(&mut self) -> TransportFuture<'_, Option<String>> {
        Box::pin(async move {
            if self.stdout.is_empty() {
                return std::future::pending().await;
            }
            if !self.boot.is_zero() {
                tokio::time::sleep(self.boot).await;
                self.boot = Duration::ZERO;
            }
            match self.stdout.pop_front() {
                Some(Value::Null) | None => Ok(None),
                Some(line) => Ok(Some(line.to_string())),
            }
        })
    }

    fn exit_report(&mut self) -> TransportFuture<'_, ClaudeExitReport> {
        Box::pin(async {
            Ok(ClaudeExitReport {
                code: Some(1),
                signal: None,
                stderr_tail: "token=sk-private-123".to_owned(),
            })
        })
    }
}

impl FakeCli {
    fn end(&self, how: &'static str) {
        self.seen.lock().unwrap().ends.push((self.attempt, how));
    }
}

impl Drop for FakeCli {
    fn drop(&mut self) {
        self.end("drop");
    }
}

impl ClaudeQueryTransport for FakeCli {
    fn kill_and_wait(self) -> CloseFuture {
        self.end("kill");
        Box::pin(async move {
            if !self.exits {
                std::future::pending::<()>().await;
            }
        })
    }

    fn close(self) -> CloseFuture {
        self.end("close");
        Box::pin(async {})
    }
}

struct Harness {
    runner: ClaudeAgentSdkQueryRunner<FakeCli>,
    seen: Arc<Mutex<Seen>>,
}

struct Cli {
    boot: Duration,
    exits: bool,
    boot_timeout: Duration,
}

impl Default for Cli {
    fn default() -> Self {
        Self {
            boot: Duration::ZERO,
            exits: true,
            boot_timeout: Duration::from_secs(20),
        }
    }
}

fn no_worker() -> ClaudeHistoryWorkerHost {
    ClaudeHistoryWorkerHost {
        executable_path: "/nowhere/ortres-node".to_owned(),
        is_executable: false,
        entry: "/nowhere/claude-history-worker.mjs".to_owned(),
    }
}

fn log_warning(seen: &Arc<Mutex<Seen>>) -> LogWarning {
    let seen = Arc::clone(seen);
    Arc::new(move |message, annotations| {
        seen.lock()
            .unwrap()
            .warnings
            .push((message.to_owned(), annotations));
    })
}

fn protocol_logger_for(seen: &Arc<Mutex<Seen>>) -> ProtocolLoggerFor {
    let seen = Arc::clone(seen);
    Arc::new(move |_, _| {
        let seen = Arc::clone(&seen);
        Arc::new(move |event| {
            seen.lock().unwrap().logged.push(event);
            futures::future::ready(()).boxed()
        })
    })
}

fn harness(
    cli: Cli,
    script: impl Fn(usize, &Value) -> Vec<Value> + Send + Sync + 'static,
) -> Harness {
    let seen = Arc::new(Mutex::new(Seen::default()));
    let script: Script = Arc::new(script);
    let spawn_seen = Arc::clone(&seen);
    let runner = ClaudeAgentSdkQueryRunner {
        spawn: Arc::new(move |options, _| {
            let attempt = {
                let mut seen = spawn_seen.lock().unwrap();
                seen.spawned.push(options);
                seen.written.push(Vec::new());
                seen.written.len() - 1
            };
            let fake = FakeCli {
                attempt,
                seen: Arc::clone(&spawn_seen),
                script: Arc::clone(&script),
                stdout: VecDeque::new(),
                boot: cli.boot,
                exits: cli.exits,
            };
            async move { Ok(fake) }.boxed()
        }),
        history: Arc::new(no_worker()),
        host_environment: vec![("PATH".to_owned(), "/bin".to_owned())],
        agent_scope: Arc::new(AgentScope),
        protocol_logger_for: Some(protocol_logger_for(&seen)),
        get_subagent_messages: Arc::new(|_, _, _| {
            async { Err("not looked up".to_owned()) }.boxed()
        }),
        log_warning: log_warning(&seen),
        timeouts: ClaudeQueryTimeouts {
            boot: cli.boot_timeout,
            mcp_registration: Duration::from_millis(100),
            close: Duration::from_millis(100),
        },
    };
    Harness { runner, seen }
}

fn subtype(frame: &Value) -> &str {
    frame["request"]["subtype"].as_str().unwrap_or_default()
}

fn answer(frame: &Value, response: Value) -> Value {
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": frame["request_id"],
            "response": response,
        },
    })
}

fn registered(frame: &Value) -> Vec<Value> {
    match subtype(frame) {
        "initialize" => vec![answer(frame, json!({}))],
        "mcp_set_servers" => vec![answer(
            frame,
            json!({ "added": ["t3-code"], "removed": [], "errors": {} }),
        )],
        _ => Vec::new(),
    }
}

/// Boots, and never answers a registration of the attempts before `works_from`.
fn stalls_before(works_from: usize) -> impl Fn(usize, &Value) -> Vec<Value> + Send + Sync {
    move |attempt, frame| {
        if attempt < works_from && subtype(frame) == "mcp_set_servers" {
            Vec::new()
        } else {
            registered(frame)
        }
    }
}

fn mcp_servers() -> Value {
    json!({
        "t3-code": {
            "type": "http",
            "url": "http://localhost:3773/mcp",
            "headers": { "Authorization": "Bearer test-mcp-credential" },
        },
    })
}

/// `resumedMcpQueryInput`, with the changes of a test; a null removes an option.
fn query_input(changes: Value) -> ClaudeAgentSdkQueryOpenInput {
    let mut options = json!({
        "resume": FORK_SESSION_ID,
        "model": "claude-sonnet-4-6",
        "tools": [],
        "permissionMode": "default",
        "mcpServers": mcp_servers(),
        "pathToClaudeCodeExecutable": "/opt/claude/claude",
    })
    .as_object()
    .unwrap()
    .clone();
    for (name, value) in changes.as_object().unwrap() {
        options.insert(name.clone(), value.clone());
    }
    options.retain(|_, value| !value.is_null());
    ClaudeAgentSdkQueryOpenInput {
        options,
        thread_id: "thread-restart-registration".to_owned(),
        provider_session_id: "session-restart-registration".to_owned(),
        ..Default::default()
    }
}

fn fresh_input() -> ClaudeAgentSdkQueryOpenInput {
    query_input(json!({ "resume": null, "sessionId": FORK_SESSION_ID }))
}

fn without_servers() -> ClaudeAgentSdkQueryOpenInput {
    query_input(json!({ "mcpServers": null }))
}

fn failure_message(error: &ClaudeAgentSdkQueryRunnerError) -> String {
    let cause = json!({ "_tag": "ProviderAdapterTurnStartError", "cause": error.to_cause() });
    make_provider_failure(&ProviderFailureInput {
        cause: Some(&cause),
        ..Default::default()
    })
    .message
}

fn recorded_phases() -> (OnStartupPhase, Arc<Mutex<Vec<String>>>) {
    let phases = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&phases);
    let on_startup_phase: OnStartupPhase = Arc::new(move |phase| {
        record
            .lock()
            .unwrap()
            .push(phase.unwrap_or("ended").to_owned());
    });
    (on_startup_phase, phases)
}

async fn first_error(session: &ClaudeAgentSdkQuerySession) -> ClaudeAgentSdkQueryRunnerError {
    session
        .messages()
        .filter_map(|message| std::future::ready(message.err()))
        .next()
        .await
        .expect("the messages fail")
}

fn user_message(text: &str) -> Value {
    json!({
        "type": "user",
        "message": { "role": "user", "content": text },
        "parent_tool_use_id": null,
        "session_id": FORK_SESSION_ID,
    })
}

// ClaudeAgentSdkQueryRunner.test.ts:265 "reopens a stalled MCP registration before delivering the
// resumed prompt"
#[tokio::test]
async fn reopens_a_stalled_mcp_registration_before_delivering_the_resumed_prompt() {
    let harness = harness(Cli::default(), stalls_before(1));
    let session = harness.runner.open(&query_input(json!({}))).await.unwrap();
    let message = user_message("Continue where you left off.");
    session.offer(message.clone(), None).await.unwrap();

    let seen = harness.seen.lock().unwrap();
    assert_eq!(seen.spawned.len(), 2);
    assert_eq!(seen.ends, [(0, "kill"), (0, "drop")]);
    for spawned in &seen.spawned {
        assert!(
            spawned
                .args
                .iter()
                .any(|argument| argument.contains(FORK_SESSION_ID))
        );
        assert!(
            !spawned
                .args
                .iter()
                .any(|argument| argument.contains("test-mcp-credential"))
        );
    }
    assert_eq!(seen.written[1][1]["request"]["servers"], mcp_servers());
    // Only the second CLI got the prompt.
    assert_eq!(seen.written[0].len(), 2);
    assert_eq!(seen.written[1][2..], [message]);
    assert_eq!(
        seen.warnings,
        [(
            "orchestration-v2.claude-mcp-registration-timeout".to_owned(),
            json!({
                "threadId": "thread-restart-registration",
                "providerSessionId": "session-restart-registration",
                "phase": "setMcpServers",
            }),
        )]
    );
}

// ClaudeAgentSdkQueryRunner.test.ts:330 "reads Claude's permission rules only when no settings
// file was skipped" (3 cases)
#[tokio::test]
async fn reads_permission_rules_only_when_no_settings_file_was_skipped() {
    let rules = json!([{ "behavior": "deny", "rule": "mcp__probe__redeploy" }]);
    for (case, response, failure) in [
        (
            "a readable rule list",
            json!({ "state": { "rules": rules } }),
            None,
        ),
        (
            "a settings file Claude skipped",
            json!({ "state": { "rules": rules, "errors": [{ "file": "settings.json" }] } }),
            Some("Claude skipped 1 settings file(s)"),
        ),
        (
            "a reply without a rule list",
            json!({}),
            Some("missing field `state`"),
        ),
    ] {
        let harness = harness(Cli::default(), move |_, frame| {
            vec![answer(frame, response.clone())]
        });
        let session = harness.runner.open(&without_servers()).await.unwrap();
        let listed = session.list_permission_rules().await;
        match failure {
            None => assert_eq!(
                listed.unwrap(),
                [ClaudePermissionRule {
                    behavior: ClaudePermissionRuleBehavior::Deny,
                    rule: "mcp__probe__redeploy".to_owned(),
                    not_in_effect: None,
                }],
                "{case}"
            ),
            Some(failure) => {
                let error = listed.unwrap_err();
                assert_eq!(error.method, "listPermissionRules");
                assert_eq!(error.cause.to_string(), failure, "{case}");
            }
        }
    }
}

// ClaudeAgentSdkQueryRunner.test.ts:360 "only retries after confirmed process exit" (2 cases)
#[tokio::test]
async fn only_retries_after_confirmed_process_exit() {
    for exits in [true, false] {
        let harness = harness(
            Cli {
                exits,
                ..Cli::default()
            },
            stalls_before(1),
        );
        let opened = harness.runner.open(&query_input(json!({}))).await;
        assert_eq!(opened.is_ok(), exits);
        if let Err(error) = opened {
            assert_eq!(error.method, "close");
            assert!(!error.is_mcp_registration_timeout());
        }
        let seen = harness.seen.lock().unwrap();
        assert_eq!(seen.spawned.len(), if exits { 2 } else { 1 });
        assert_eq!(seen.ends[0], (0, "kill"));
    }
}

// ClaudeAgentSdkQueryRunner.test.ts:431 "stops retrying MCP registration after two timeouts and
// reports the cause"
#[tokio::test]
async fn stops_retrying_mcp_registration_after_two_timeouts_and_reports_the_cause() {
    let harness = harness(Cli::default(), stalls_before(usize::MAX));
    let error = harness
        .runner
        .open(&query_input(json!({})))
        .await
        .err()
        .unwrap();
    assert_eq!(error.method, "setMcpServers");
    assert_eq!(
        failure_message(&error),
        "Claude timed out while registering its MCP tools. Retry the turn; if it keeps failing, check Claude and the server logs."
    );
    let seen = harness.seen.lock().unwrap();
    assert_eq!(seen.spawned.len(), 2);
    assert_eq!(
        seen.ends,
        [(0, "kill"), (0, "drop"), (1, "kill"), (1, "drop")]
    );
}

// ClaudeAgentSdkQueryRunner.test.ts:469 "cancels a stalled registration without retrying or
// retaining its prompt queue"
#[tokio::test]
async fn cancels_a_stalled_registration_without_retrying() {
    let registration_started = Arc::new(Notify::new());
    let started = Arc::clone(&registration_started);
    let mut harness = harness(Cli::default(), move |_, frame| {
        if subtype(frame) == "mcp_set_servers" {
            started.notify_one();
            return Vec::new();
        }
        registered(frame)
    });
    harness.runner.timeouts.mcp_registration = Duration::from_secs(60);
    let input = query_input(json!({}));
    tokio::select! {
        _ = harness.runner.open(&input) => panic!("the registration never ends"),
        () = registration_started.notified() => {}
    }
    let seen = harness.seen.lock().unwrap();
    assert_eq!(seen.spawned.len(), 1);
    assert_eq!(seen.ends, [(0, "drop")]);
}

// ClaudeAgentSdkQueryRunner.test.ts:498 "reports MCP startup after the CLI boots, while it
// registers the servers"
#[tokio::test]
async fn reports_mcp_startup_after_the_cli_boots() {
    let (on_startup_phase, steps) = recorded_phases();
    let script_steps = Arc::clone(&steps);
    let harness = harness(Cli::default(), move |_, frame| {
        script_steps.lock().unwrap().push(
            match subtype(frame) {
                "initialize" => "booted",
                _ => "registered",
            }
            .to_owned(),
        );
        registered(frame)
    });
    let session = harness
        .runner
        .open(&ClaudeAgentSdkQueryOpenInput {
            on_startup_phase: Some(on_startup_phase),
            ..fresh_input()
        })
        .await
        .unwrap();
    session.close().await;
    assert_eq!(
        *steps.lock().unwrap(),
        ["booted", "mcp", "registered", "ended"]
    );
    assert_eq!(harness.seen.lock().unwrap().ends[0], (0, "close"));
}

// ClaudeAgentSdkQueryRunner.test.ts:530 "retries a fresh session once after MCP registration times
// out"
#[tokio::test]
async fn retries_a_fresh_session_once_after_mcp_registration_times_out() {
    let (on_startup_phase, phases) = recorded_phases();
    let harness = harness(Cli::default(), stalls_before(1));
    let opened = harness
        .runner
        .open(&ClaudeAgentSdkQueryOpenInput {
            on_startup_phase: Some(on_startup_phase),
            ..fresh_input()
        })
        .await;
    assert!(opened.is_ok());
    // The replacement CLI boots without the timed-out attempt's phase.
    assert_eq!(*phases.lock().unwrap(), ["mcp", "ended", "mcp", "ended"]);
    let seen = harness.seen.lock().unwrap();
    assert_eq!(seen.spawned.len(), 2);
    let names_session = |attempt: usize| {
        seen.spawned[attempt]
            .args
            .iter()
            .any(|argument| argument.contains(FORK_SESSION_ID))
    };
    assert!(names_session(0));
    // A fresh ID may already have a transcript, so the retry must not open it as fresh again.
    assert!(!names_session(1));
}

// ClaudeAgentSdkQueryRunner.test.ts:575 "opens after a slow CLI boot"
#[tokio::test]
async fn opens_after_a_slow_cli_boot() {
    // The boot outlasts the registration's own deadline.
    let harness = harness(
        Cli {
            boot: Duration::from_millis(300),
            ..Cli::default()
        },
        |_, frame| registered(frame),
    );
    assert!(harness.runner.open(&fresh_input()).await.is_ok());
    assert_eq!(harness.seen.lock().unwrap().spawned.len(), 1);
}

// ClaudeAgentSdkQueryRunner.test.ts:575 "times out a CLI that never boots"
#[tokio::test]
async fn times_out_a_cli_that_never_boots() {
    let harness = harness(
        Cli {
            boot_timeout: Duration::from_millis(100),
            ..Cli::default()
        },
        |_, _| Vec::new(),
    );
    let error = harness.runner.open(&fresh_input()).await.err().unwrap();
    assert_eq!(error.method, "initialize");
    assert_eq!(
        failure_message(&error),
        "Claude timed out while starting up. Retry the turn; if it keeps failing, check Claude and the server logs."
    );
    assert_eq!(harness.seen.lock().unwrap().spawned.len(), 2);
}

#[tokio::test]
async fn names_the_mcp_servers_the_cli_could_not_register() {
    let harness = harness(Cli::default(), |_, frame| match subtype(frame) {
        "mcp_set_servers" => vec![answer(
            frame,
            json!({ "added": [], "removed": [], "errors": { "t3-code": "Bearer refused" } }),
        )],
        _ => registered(frame),
    });
    harness
        .runner
        .open(&query_input(json!({})))
        .await
        .map(drop)
        .unwrap();
    assert_eq!(
        harness.seen.lock().unwrap().warnings,
        [(
            "orchestration-v2.claude-mcp-servers-unavailable".to_owned(),
            json!({ "threadId": "thread-restart-registration", "servers": ["t3-code"] }),
        )]
    );
}

#[tokio::test]
async fn a_cli_that_ends_while_starting_fails_its_messages() {
    // `Value::Null` ends the output.
    let harness = harness(Cli::default(), |_, _| vec![Value::Null]);
    let session = harness.runner.open(&query_input(json!({}))).await.unwrap();
    let error = first_error(&session).await;
    assert_eq!(error.method, "fromAsyncIterable");
    let message = failure_message(&error);
    assert!(message.contains("Claude Code process exited with code 1"));
    assert!(!message.contains("sk-private-123"));
    let seen = harness.seen.lock().unwrap();
    assert_eq!(seen.spawned.len(), 1);
    assert_eq!(
        seen.warnings.last().unwrap(),
        &(
            "orchestration-v2.claude-startup-exit".to_owned(),
            json!({
                "threadId": "thread-restart-registration",
                "status": "Claude Code process exited with code 1",
                "stderr": "token=sk-private-123",
            }),
        )
    );
}

// ClaudeAdapterV2.test.ts "commits queued delivery before interruptible protocol logging"
#[tokio::test]
async fn a_prompt_counts_as_queued_before_it_is_logged() {
    let mut harness = harness(Cli::default(), |_, frame| registered(frame));
    let (logging, mut logged) = tokio::sync::mpsc::unbounded_channel();
    harness.runner.protocol_logger_for = Some(Arc::new(move |_, _| {
        let logging = logging.clone();
        Arc::new(move |event| {
            if event["payload"]["type"] == "prompt.offer" {
                logging.send(()).unwrap();
                futures::future::pending().boxed()
            } else {
                futures::future::ready(()).boxed()
            }
        })
    }));
    let session = harness.runner.open(&without_servers()).await.unwrap();
    let queued = Arc::new(AtomicBool::new(false));
    let on_queued = Arc::clone(&queued);
    let message = json!({
        "type": "user", "message": { "role": "user", "content": "Inspect the attachment." },
    });
    let offering = session.offer(
        message,
        Some(Box::new(move || on_queued.store(true, Ordering::SeqCst))),
    );
    tokio::select! {
        result = offering => panic!("the log never ends: {result:?}"),
        started = logged.recv() => assert!(started.is_some()),
    }
    assert!(queued.load(Ordering::SeqCst));
    session.close().await;
}

#[tokio::test]
async fn sends_each_control_request_and_logs_what_it_did() {
    let harness = harness(Cli::default(), |_, frame| {
        let response = match subtype(frame) {
            "background_tasks" => json!({ "backgrounded": false }),
            "mcp_status" => json!({ "mcpServers": [{ "name": "t3-code" }] }),
            "mcp_read_resource" => json!({ "contents": [] }),
            "mcp_authenticate" => {
                json!({ "authUrl": "https://auth.test/", "requiresUserAction": true })
            }
            "mcp_call" => json!({ "content": [] }),
            _ => json!({}),
        };
        vec![answer(frame, response)]
    });
    let session = harness.runner.open(&without_servers()).await.unwrap();
    session.set_model("claude-opus").await.unwrap();
    session
        .apply_flag_settings(&json!({ "effortLevel": "high" }))
        .await
        .unwrap();
    session.set_permission_mode("plan").await.unwrap();
    session.rename_session("A title").await.unwrap();
    session.stop_task("task-1").await.unwrap();
    assert!(!session.background_tasks("tool-1").await.unwrap());
    assert_eq!(
        session.mcp_server_status().await.unwrap(),
        [json!({ "name": "t3-code" })]
    );
    assert_eq!(
        session
            .read_mcp_resource("t3-code", "ui://x")
            .await
            .unwrap(),
        json!({ "contents": [] })
    );
    assert_eq!(
        session
            .mcp_authenticate("t3-code")
            .await
            .unwrap()
            .as_deref(),
        Some("https://auth.test/")
    );
    session
        .mcp_submit_oauth_callback_url("t3-code", "http://localhost/cb")
        .await
        .unwrap();
    session.reconnect_mcp_server("t3-code").await.unwrap();
    let arguments = json!({ "a": 1 }).as_object().unwrap().clone();
    assert_eq!(
        session
            .call_mcp_tool("mcp__t__x", &arguments)
            .await
            .unwrap(),
        json!({ "content": [] })
    );
    session.interrupt().await.unwrap();
    session.close().await;

    let seen = harness.seen.lock().unwrap();
    let requests: Vec<&Value> = seen.written[0][1..]
        .iter()
        .map(|frame| &frame["request"])
        .collect();
    assert_eq!(
        requests,
        [
            &json!({ "subtype": "set_model", "model": "claude-opus" }),
            &json!({ "subtype": "apply_flag_settings", "settings": { "effortLevel": "high" } }),
            &json!({ "subtype": "set_permission_mode", "mode": "plan" }),
            &json!({ "subtype": "rename_session", "title": "A title", "source": "host" }),
            &json!({ "subtype": "stop_task", "task_id": "task-1" }),
            &json!({ "subtype": "background_tasks", "tool_use_id": "tool-1" }),
            &json!({ "subtype": "mcp_status" }),
            &json!({ "subtype": "mcp_read_resource", "serverName": "t3-code", "uri": "ui://x" }),
            &json!({ "subtype": "mcp_authenticate", "serverName": "t3-code" }),
            &json!({
                "subtype": "mcp_oauth_callback_url",
                "serverName": "t3-code",
                "callbackUrl": "http://localhost/cb",
            }),
            &json!({ "subtype": "mcp_reconnect", "serverName": "t3-code" }),
            &json!({
                "subtype": "mcp_call",
                "tool": "mcp__t__x",
                "arguments": { "a": 1 },
                "result_not_for_model": true,
            }),
            &json!({ "subtype": "interrupt" }),
        ]
    );
    let logged: Vec<Value> = seen.logged[1..]
        .iter()
        .map(|event| {
            assert_eq!(event["direction"], "outgoing");
            assert_eq!(event["stage"], "decoded");
            event["payload"].clone()
        })
        .collect();
    assert_eq!(seen.logged[0]["payload"]["type"], "query.open");
    assert_eq!(
        logged,
        [
            json!({ "type": "query.set_model", "model": "claude-opus" }),
            json!({ "type": "query.apply_flag_settings", "settings": { "effortLevel": "high" } }),
            json!({ "type": "query.set_permission_mode", "mode": "plan" }),
            json!({ "type": "query.rename_session", "title": "A title" }),
            json!({ "type": "query.stop_task", "taskId": "task-1" }),
            json!({ "type": "query.background_tasks", "toolUseId": "tool-1" }),
            json!({ "type": "query.interrupt" }),
            json!({ "type": "query.close" }),
        ]
    );
}

#[tokio::test]
async fn a_sign_in_without_a_user_step_has_no_address() {
    let harness = harness(Cli::default(), |_, frame| {
        vec![answer(frame, json!({ "authUrl": "https://auth.test/" }))]
    });
    let session = harness.runner.open(&without_servers()).await.unwrap();
    assert_eq!(session.mcp_authenticate("t3-code").await.unwrap(), None);
}

#[tokio::test]
async fn a_refused_request_fails_with_the_answer_of_the_cli() {
    let harness = harness(Cli::default(), |_, frame| {
        vec![json!({
            "type": "control_response",
            "response": {
                "subtype": "error",
                "request_id": frame["request_id"],
                "error": "no such model",
            },
        })]
    });
    let session = harness.runner.open(&without_servers()).await.unwrap();
    let error = session.set_model("x").await.unwrap_err();
    assert_eq!(error.method, "setModel");
    assert_eq!(error.to_string(), "Claude Agent SDK query failed.");
    assert_eq!(error.cause.to_string(), "no such model");
}

#[tokio::test]
async fn delivers_messages_and_permission_requests_and_answers_them() {
    let harness = harness(Cli::default(), |_, frame| {
        if frame["type"] != "user" {
            return Vec::new();
        }
        vec![
            json!({ "type": "assistant", "message": { "content": [] } }),
            json!({
                "type": "control_request",
                "request_id": "permission-1",
                "request": { "subtype": "can_use_tool", "tool_name": "Bash", "input": {} },
            }),
        ]
    });
    let session = harness.runner.open(&without_servers()).await.unwrap();
    let queued = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&queued);
    session
        .offer(
            user_message("hi"),
            Some(Box::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
            })),
        )
        .await
        .unwrap();
    assert_eq!(queued.load(Ordering::SeqCst), 1);
    let mut messages = session.messages();
    assert!(matches!(
        messages.next().await.unwrap().unwrap(),
        ClaudeInbound::Message(message) if message["type"] == "assistant"
    ));
    let Some(Ok(ClaudeInbound::ToolPermission(request))) = messages.next().await else {
        panic!("the permission request is an item of the stream");
    };
    assert_eq!(request.tool_name, "Bash");
    assert!(
        session
            .answer_permission(*request, json!({ "behavior": "deny", "message": "no" }))
            .await
            .unwrap()
    );
    let answered = harness.seen.lock().unwrap().written[0]
        .last()
        .unwrap()
        .clone();
    assert_eq!(answered["response"]["request_id"], "permission-1");
    assert_eq!(answered["response"]["response"]["behavior"], "deny");
    // One query has one reader.
    assert!(session.messages().next().await.is_none());

    session.close().await;
    assert!(messages.next().await.is_none());
}

#[tokio::test]
async fn a_closed_session_fails_its_open_requests_and_later_ones() {
    let asked = Arc::new(Notify::new());
    let script_asked = Arc::clone(&asked);
    let harness = harness(Cli::default(), move |_, frame| {
        if subtype(frame) == "interrupt" {
            script_asked.notify_one();
        }
        Vec::new()
    });
    let session = harness.runner.open(&without_servers()).await.unwrap();
    let (interrupted, ()) = tokio::join!(session.interrupt(), async {
        asked.notified().await;
        session.close().await;
    });
    for result in [interrupted, session.interrupt().await] {
        assert_eq!(
            result.unwrap_err().cause.to_string(),
            "Query closed before response received"
        );
    }
}

#[tokio::test]
async fn a_dropped_session_stops_its_cli() {
    let harness = harness(Cli::default(), |_, _| Vec::new());
    let session = harness.runner.open(&without_servers()).await.unwrap();
    let mut messages = session.messages();
    drop(session);
    assert!(messages.next().await.is_none());
    drop(messages);
    // The stream ends as the task that owns the CLI does; let it finish.
    while harness.seen.lock().unwrap().ends.is_empty() {
        tokio::task::yield_now().await;
    }
    assert_eq!(harness.seen.lock().unwrap().ends, [(0, "drop")]);
}

#[test]
fn logs_query_options_without_their_secrets() {
    let options = json!({
        "env": { "ANTHROPIC_API_KEY": "sk-private-123" },
        "mcpServers": mcp_servers(),
        "settings": { "env": { "TOKEN": "sk-private-123" }, "model": "x" },
        "extraArgs": { "debug": null },
        "canUseTool": true,
        "includePartialMessages": true,
        "allowDangerouslySkipPermissions": false,
        "effort": "high",
        "cwd": "/repo",
        "model": "claude-sonnet-4-6",
        "title": "private title",
    });
    assert_eq!(
        logged_claude_query_options(options.as_object().unwrap()),
        json!({
            "model": "claude-sonnet-4-6",
            "cwd": "/repo",
            "settingKeys": ["env", "model"],
            "effort": "high",
            "includePartialMessages": true,
            "hasExtraArgs": true,
            "hasCanUseTool": true,
            "hasEnvironment": true,
            "hasMcpServers": true,
        })
    );
}

#[test]
fn starts_the_history_worker_as_the_server_hosts_it() {
    let host = |is_executable, entry: &str| ClaudeHistoryWorkerHost {
        executable_path: "node".to_owned(),
        is_executable,
        entry: entry.to_owned(),
    };
    assert_eq!(
        host(false, "/srv/claude-history-worker.ts").arguments(),
        [
            "--experimental-strip-types",
            "/srv/claude-history-worker.ts"
        ]
    );
    assert_eq!(
        host(false, "/srv/claude-history-worker.mjs").arguments(),
        ["/srv/claude-history-worker.mjs"]
    );
    assert_eq!(
        host(true, "/srv/claude-history-worker.mjs").arguments(),
        ["__claude-history"]
    );
}

#[test]
fn rejects_a_malformed_history() {
    let message = json!({ "type": "user", "uuid": "u1", "message": { "content": "hi" } });
    assert_eq!(
        decode_claude_history_messages(&json!([message]).to_string()),
        Ok(vec![message.clone()])
    );
    for malformed in [
        json!({ "uuid": "u1", "message": { "content": "hi" } }),
        json!({ "type": "user", "message": { "content": "hi" } }),
        json!({ "type": "user", "uuid": "u1", "message": {} }),
    ] {
        assert_eq!(
            decode_claude_history_messages(&json!([message, malformed]).to_string()),
            Err("Claude history message 1 is malformed".to_owned())
        );
    }
    assert!(decode_claude_history_messages("{}").is_err());
}

#[tokio::test]
async fn looks_up_a_subagent_by_its_messages() {
    let mut harness = harness(Cli::default(), |_, _| Vec::new());
    let asked = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&asked);
    harness.runner.get_subagent_messages = Arc::new(move |session_id, agent_id, options| {
        record.lock().unwrap().push((session_id, agent_id, options));
        async {
            Ok(vec![
                json!({ "type": "user", "parent_tool_use_id": "tool-1", "message": {} }),
                json!({ "type": "assistant", "message": { "model": "first" } }),
                json!({ "type": "assistant", "message": { "model": "last" } }),
                json!({ "type": "assistant", "message": {} }),
                json!({ "type": "user", "message": { "model": "not a reply" } }),
            ])
        }
        .boxed()
    });
    let mut input = ClaudeAgentSdkSubagentLookupInput {
        session_id: "session-1".to_owned(),
        agent_id: "agent-1".to_owned(),
        dir: Some("/repo".to_owned()),
        thread_id: "thread-1".to_owned(),
        provider_session_id: "provider-session-1".to_owned(),
    };
    let runner = &harness.runner;
    assert_eq!(
        runner
            .subagent_launch_tool_use_id(&input)
            .await
            .unwrap()
            .as_deref(),
        Some("tool-1")
    );
    input.dir = None;
    assert_eq!(
        runner.subagent_model(&input).await.unwrap().as_deref(),
        Some("last")
    );
    let asked: Vec<Value> = asked
        .lock()
        .unwrap()
        .iter()
        .map(|(session_id, agent_id, options)| json!([session_id, agent_id, options]))
        .collect();
    assert_eq!(
        asked,
        [
            json!(["session-1", "agent-1", { "dir": "/repo", "limit": 1 }]),
            json!(["session-1", "agent-1", {}]),
        ]
    );
    let logged = harness.seen.lock().unwrap().logged.clone();
    assert_eq!(
        logged,
        [
            json!({
                "direction": "outgoing",
                "stage": "decoded",
                "payload": {
                    "type": "subagent.lookup",
                    "sessionId": "session-1",
                    "agentId": "agent-1",
                },
            }),
            json!({
                "direction": "incoming",
                "stage": "decoded",
                "payload": { "type": "subagent.found", "toolUseId": "tool-1" },
            }),
        ]
    );
}

#[tokio::test]
async fn a_history_worker_that_does_not_start_fails_the_resume_before_a_cli_starts() {
    let harness = harness(Cli::default(), |_, _| Vec::new());
    let error = harness
        .runner
        .open(&ClaudeAgentSdkQueryOpenInput {
            resume: true,
            ..without_servers()
        })
        .await
        .err()
        .unwrap();
    assert_eq!(error.method, "getSessionMessages");
    assert_eq!(harness.seen.lock().unwrap().spawned.len(), 0);
}

// ---------------------------------------------------------------------------------------------
// The real history worker
// ---------------------------------------------------------------------------------------------

/// A checkout with `node_modules`, whose history worker these cases run with `node`.
const NODE_CHECKOUT_ENV: &str = "ORTRES_NODE_CHECKOUT";

fn real_worker() -> Option<ClaudeHistoryWorkerHost> {
    let Ok(checkout) = std::env::var(NODE_CHECKOUT_ENV) else {
        eprintln!("SKIPPED: set {NODE_CHECKOUT_ENV} to a checkout with node_modules to run this");
        return None;
    };
    Some(ClaudeHistoryWorkerHost {
        executable_path: "node".to_owned(),
        is_executable: false,
        entry: format!("{checkout}/apps/server/src/claude-history-worker.ts"),
    })
}

fn session_entry(uuid: &str, parent: Option<&str>, role: &str, content: Value) -> Value {
    json!({
        "type": role,
        "uuid": uuid,
        "parentUuid": parent,
        "sessionId": FORK_SESSION_ID,
        "cwd": "/repo",
        "isSidechain": false,
        "timestamp": "2026-10-01T00:00:00.000Z",
        "message": { "role": role, "content": content },
    })
}

/// A config folder that stores the session of project `/repo`, and that project's folder.
fn write_claude_session(entries: &[Value]) -> (tempfile::TempDir, std::path::PathBuf) {
    let config = tempfile::tempdir().unwrap();
    let project = config.path().join("projects").join("-repo");
    std::fs::create_dir_all(&project).unwrap();
    let lines: Vec<String> = entries.iter().map(Value::to_string).collect();
    std::fs::write(
        project.join(format!("{FORK_SESSION_ID}.jsonl")),
        lines.join("\n"),
    )
    .unwrap();
    (config, project)
}

fn environment_with(config: &Path) -> Vec<(String, String)> {
    std::env::vars()
        .filter(|(name, _)| name != "CLAUDE_CONFIG_DIR")
        .chain([(
            "CLAUDE_CONFIG_DIR".to_owned(),
            config.to_string_lossy().into_owned(),
        )])
        .collect()
}

/// Forks the session and reads the transcript the fork wrote.
async fn fork(
    worker: ClaudeHistoryWorkerHost,
    entries: &[Value],
) -> (ClaudeSessionForkResult, Vec<Value>) {
    let (config, project) = write_claude_session(entries);
    let mut harness = harness(Cli::default(), |_, _| Vec::new());
    harness.runner.history = Arc::new(worker);
    let forked = harness
        .runner
        .fork_session(&ClaudeAgentSdkSessionForkInput {
            session_id: FORK_SESSION_ID.to_owned(),
            options: json!({ "dir": "/repo" }),
            environment: environment_with(config.path()),
            thread_id: "thread-fork".to_owned(),
            provider_session_id: "session-fork".to_owned(),
        })
        .await
        .unwrap_or_else(|error| panic!("{}", error.cause));
    let transcript =
        std::fs::read_to_string(project.join(format!("{}.jsonl", forked.session_id))).unwrap();
    let entries = transcript
        .trim()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    (forked, entries)
}

// ClaudeAgentSdkQueryRunner.test.ts:80 "forks a session stored under the instance's own
// CLAUDE_CONFIG_DIR"
#[tokio::test]
async fn forks_a_session_stored_under_the_instances_own_config_dir() {
    let Some(worker) = real_worker() else { return };
    let user = "aaaaaaaa-0000-4000-8000-000000000001";
    let (forked, transcript) = fork(
        worker,
        &[
            session_entry(user, None, "user", json!("hello")),
            session_entry(
                "aaaaaaaa-0000-4000-8000-000000000002",
                Some(user),
                "assistant",
                json!([{ "type": "text", "text": "hi" }]),
            ),
        ],
    )
    .await;
    assert_ne!(forked.session_id, FORK_SESSION_ID);
    assert!(
        transcript
            .iter()
            .any(|entry| entry["message"]["content"] == "hello")
    );
    let head = transcript
        .iter()
        .rfind(|entry| entry["type"] == "assistant")
        .unwrap();
    assert_eq!(head["message"]["content"][0]["text"], "hi");
    assert_eq!(forked.head_message_id.as_deref(), head["uuid"].as_str());
}

// ClaudeAgentSdkQueryRunner.test.ts:120 "forked Claude sessions keep their compaction chain"
#[tokio::test]
async fn forked_sessions_keep_their_compaction_chain() {
    let Some(worker) = real_worker() else { return };
    let uuid = |id: u32| format!("bbbbbbbb-0000-4000-8000-00000000000{id}");
    let turn = |id: u32, parent: u32, role: &str| {
        let content = match role {
            "user" => json!(format!("question {id}")),
            _ => json!([{ "type": "text", "text": format!("answer {id}") }]),
        };
        let parent = (parent != 0).then(|| uuid(parent));
        session_entry(&uuid(id), parent.as_deref(), role, content)
    };
    let mut boundary = turn(5, 0, "user");
    let fields = boundary.as_object_mut().unwrap();
    fields.shift_remove("message");
    fields.extend(
        json!({
            "type": "system",
            "subtype": "compact_boundary",
            "content": "Conversation compacted",
            "logicalParentUuid": uuid(4),
            "compactMetadata": {
                "trigger": "manual",
                "preTokens": 19979,
                "preservedSegment": {
                    "headUuid": uuid(3),
                    "anchorUuid": uuid(6),
                    "tailUuid": uuid(4),
                },
                "preservedMessages": {
                    "anchorUuid": uuid(6),
                    "uuids": [uuid(3), uuid(4)],
                    "allUuids": [uuid(3), uuid(4)],
                },
                "postTokens": 3589,
            },
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    let mut summary = turn(6, 5, "user");
    summary["isCompactSummary"] = json!(true);
    summary["isVisibleInTranscriptOnly"] = json!(true);
    let (_, transcript) = fork(
        worker,
        &[
            turn(1, 0, "user"),
            turn(2, 1, "assistant"),
            turn(3, 2, "user"),
            turn(4, 3, "assistant"),
            boundary,
            summary,
            turn(7, 4, "user"),
            turn(8, 7, "assistant"),
        ],
    )
    .await;
    let boundary = transcript
        .iter()
        .find(|entry| entry["subtype"] == "compact_boundary")
        .unwrap();
    let segment = &boundary["compactMetadata"]["preservedSegment"];
    let messages = &boundary["compactMetadata"]["preservedMessages"];
    let mut references: Vec<&Value> = segment.as_object().unwrap().values().collect();
    references.push(&messages["anchorUuid"]);
    references.extend(messages["uuids"].as_array().unwrap());
    references.extend(messages["allUuids"].as_array().unwrap());
    let dangling: Vec<&Value> = references
        .into_iter()
        .filter(|reference| !transcript.iter().any(|entry| &entry["uuid"] == *reference))
        .collect();
    assert_eq!(dangling, Vec::<&Value>::new());
}

// ClaudeAgentSdkQueryRunner.test.ts:236 "resumes a session whose history exceeds the status-probe
// output limit"
#[tokio::test]
async fn resumes_a_session_whose_history_exceeds_the_status_probe_output_limit() {
    let Some(worker) = real_worker() else { return };
    let (config, _) = write_claude_session(&[session_entry(
        "aaaaaaaa-0000-4000-8000-000000000001",
        None,
        "user",
        json!("x".repeat(9 * 1024 * 1024)),
    )]);
    let mut harness = harness(Cli::default(), |_, _| Vec::new());
    harness.runner.history = Arc::new(worker);
    let env: Map<String, Value> = environment_with(config.path())
        .into_iter()
        .map(|(name, value)| (name, value.into()))
        .collect();
    let session = harness
        .runner
        .open(&ClaudeAgentSdkQueryOpenInput {
            resume: true,
            ..query_input(json!({ "mcpServers": null, "cwd": "/repo", "env": env }))
        })
        .await
        .unwrap_or_else(|error| panic!("{}", error.cause));
    session.close().await;
    let seen = harness.seen.lock().unwrap();
    assert_eq!(seen.spawned.len(), 1);
    assert!(
        seen.spawned[0]
            .args
            .iter()
            .any(|argument| argument.contains(FORK_SESSION_ID))
    );
}

#[cfg(unix)]
#[path = "claude_query_runner_process_tests.rs"]
mod process_tests;
