//! Cancelling, and agents that end: `AcpJsonRpcConnection.test.ts`.

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};

use ortres_shared::agent_scope::{AgentScope, AgentScopeCommand, AgentScopeShape};
use pretty_assertions::assert_eq;

use super::*;
use crate::provider_acp::server_adapter::acp_session_runtime_options::AcpCancelBehavior;
use crate::provider_acp::server_adapter::{AcpCallback, AcpProtocolLogEvent, AcpProtocolLogging};

const COMPLETES_ON_CANCEL: (&str, &str) = ("T3_ACP_COMPLETE_FIRST_PROMPT_ON_CANCEL", "1");

fn native_cancel() -> Value {
    json!({ "stopReason": "cancelled", "_meta": { "nativeCancel": true } })
}

fn cancel(runtime: &AcpSessionRuntime) -> JoinHandle<Result<(), AcpError>> {
    tokio::spawn(runtime.cancel())
}

async fn joined<T>(task: JoinHandle<T>) -> T {
    within(task).await.unwrap()
}

/// The agent answers it only after reading every earlier line.
async fn round_trip(runtime: &AcpSessionRuntime) {
    within(runtime.request("_test/environment", json!({})))
        .await
        .unwrap();
}

fn cancel_received(event: &Value) -> bool {
    event["_tag"] == "ThoughtDelta" && event["text"] == "native-cancel-received"
}

/// The methods the agent read, of these ones.
fn received_methods(request_log: &Path, methods: &[&str]) -> Vec<String> {
    received(request_log)
        .iter()
        .filter_map(|message| message["method"].as_str())
        .filter(|method| methods.contains(method))
        .map(str::to_owned)
        .collect()
}

fn is_prompt_started(event: &AcpSessionRequestLogEvent) -> bool {
    event.method == "session/prompt" && event.status == AcpSessionRequestStatus::Started
}

/// Settles `held`, then waits for `released`, when an event matches.
fn holding<T: Send + 'static>(
    matches: impl Fn(&T) -> bool + Send + Sync + 'static,
    held: &AcpDeferred,
    released: &AcpDeferred,
) -> AcpCallback<T> {
    let (held, released) = (held.clone(), released.clone());
    Arc::new(move |event| {
        if !matches(&event) {
            return ready(()).boxed();
        }
        held.succeed(());
        let released = released.clone();
        async move { released.wait().await }.boxed()
    })
}

fn holding_outgoing(
    method: &'static str,
    held: &AcpDeferred,
    released: &AcpDeferred,
) -> AcpProtocolLogging {
    AcpProtocolLogging {
        log_incoming: None,
        log_outgoing: Some(true),
        logger: Some(holding(
            move |event: &AcpProtocolLogEvent| {
                event.direction == "outgoing" && event.payload.to_string().contains(method)
            },
            held,
            released,
        )),
    }
}

// AcpJsonRpcConnection.test.ts:257
#[tokio::test]
async fn waits_for_native_cancellation_and_drains_final_updates_before_another_prompt() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let mut options = agents.options(&[COMPLETES_ON_CANCEL]);
    options.cancel_behavior = Some(AcpCancelBehavior::WaitForPrompt);
    let requests = Requests::of(&mut options);
    let prompts = || {
        let started = requests.started();
        started
            .iter()
            .filter(|sent| *sent == "session/prompt")
            .count()
    };
    let runtime = agents.make(options).await;
    let events = Events::of(&runtime);
    within(runtime.start()).await.unwrap();
    let first = start_prompt(&runtime, "first", None);
    events
        .until(|event| {
            event["_tag"] == "ToolCallUpdated" && event["toolCall"]["status"] == "inProgress"
        })
        .await;
    let cancellation = cancel(&runtime);
    events.until(cancel_received).await;
    let replacement = start_prompt(&runtime, "second", None);
    round_trip(&runtime).await;
    assert!(!first.is_finished());
    assert!(!cancellation.is_finished());
    assert_eq!(prompts(), 1);

    within(runtime.request("_test/finish-cancel", json!({})))
        .await
        .unwrap();
    joined(cancellation).await.unwrap();
    assert_eq!(joined(first).await, Ok(native_cancel()));
    let seen = events.all();
    assert!(seen.iter().any(|event| {
        event["_tag"] == "ToolCallUpdated"
            && event["toolCall"]["status"] == "failed"
            && event["toolCall"]["detail"] == "Cancelled."
    }));
    let cancelled = seen
        .iter()
        .find(|event| event["_tag"] == "ContentDelta" && event["text"] == "Request cancelled.")
        .expect("the last text of the cancelled prompt is missing");
    let completed = seen.iter().filter(|event| {
        event["_tag"] == "AssistantItemCompleted" && event["itemId"] == cancelled["itemId"]
    });
    assert_eq!(completed.count(), 1);
    assert_eq!(joined(replacement).await.unwrap()["stopReason"], "end_turn");
    assert_eq!(prompts(), 2);
    agents.close(&runtime).await;
}

/// Wraps nothing and tells which unit was stopped.
struct RecordingScope(AcpDeferred<String>);

impl AgentScopeShape for RecordingScope {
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
        Box::pin(ready(AgentScopeCommand {
            command,
            args,
            unit: Some("t3code-acp-test.scope".to_owned()),
        }))
    }
    fn oom_killed(&self, thread_id: String) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        AgentScope.oom_killed(thread_id)
    }
    fn stop(&self, unit: String) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        self.0.succeed(unit);
        Box::pin(ready(()))
    }
    fn kill(&self, thread_id: String) -> Pin<Box<dyn Future<Output = bool> + Send>> {
        AgentScope.kill(thread_id)
    }
    fn clear(&self, thread_id: String) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        AgentScope.clear(thread_id)
    }
}

// AcpJsonRpcConnection.test.ts:342
#[tokio::test]
async fn reports_an_idle_child_exit_and_rejects_later_prompts() {
    let Some(mut agents) = Agents::mock().await else {
        return;
    };
    let stopped = AcpDeferred::<String>::new();
    agents.host.agent_scope = Arc::new(RecordingScope(stopped.clone()));
    let runtime = agents.started(&[]).await;
    assert!(!stopped.is_done());
    let acp = Arc::clone(&runtime.state().connection.acp);
    within(acp.raw_notify("_test/exit", json!({})))
        .await
        .unwrap();
    let event = within(runtime.get_events().next()).await;
    let Some(AcpSessionRuntimeEvent::ConnectionTerminated { error }) = event else {
        panic!("the first event is not the termination");
    };
    assert_eq!(within(stopped.wait()).await, "t3code-acp-test.scope");
    assert_eq!(error.tag(), "AcpProcessExitedError");
    assert_eq!(error.details.exit_code, Some(19));
    assert_eq!(error.details.signal, None);

    assert_eq!(prompt(&runtime, "must not run").await.unwrap_err(), error);
    assert_eq!(within(runtime.start()).await.err(), Some(error.clone()));
    assert_eq!(within(runtime.initialize()).await.unwrap_err(), error);
    assert_eq!(
        within(runtime.request("_test/environment", json!({})))
            .await
            .unwrap_err(),
        error
    );
    assert_eq!(
        within(acp.raw_notify("_test/exit", json!({})))
            .await
            .unwrap_err(),
        error
    );
    agents.close(&runtime).await;
}

// AcpJsonRpcConnection.test.ts:400
#[tokio::test]
async fn retires_a_native_runtime_when_its_prompt_caller_is_interrupted() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let mut options = agents.options(&[COMPLETES_ON_CANCEL]);
    options.cancel_behavior = Some(AcpCancelBehavior::WaitForPrompt);
    let runtime = agents.make(options).await;
    within(runtime.start()).await.unwrap();
    let dispatched = AcpDeferred::new();
    let first = start_prompt(&runtime, "first", Some(&dispatched));
    within(dispatched.wait()).await;
    first.abort();
    let error = terminated(&runtime).await;
    assert_eq!(error.tag(), "AcpTransportError");
    assert_eq!(error.method.as_deref(), Some("session/prompt"));
    assert_eq!(prompt(&runtime, "must not run").await.unwrap_err(), error);
    agents.close(&runtime).await;
}

// AcpJsonRpcConnection.test.ts:440
#[tokio::test]
async fn fails_a_pending_request_when_the_stderr_handler_rejects_the_runtime() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let failure = AcpError::transport("Sign in before continuing.", "");
    let mut options = agents.options(&[("T3_ACP_FLOOD_STDERR", "1")]);
    let refusal = failure.clone();
    options.on_stderr = Some(Arc::new(move |_| ready(Err(refusal.clone())).boxed()));
    let runtime = agents.make(options).await;
    assert_eq!(within(runtime.start()).await.err(), Some(failure.clone()));
    assert_eq!(terminated(&runtime).await, failure);
    assert_eq!(within(runtime.initialize()).await.unwrap_err(), failure);
    agents.close(&runtime).await;
}

/// Starts an agent that writes to stderr and ends before it answers.
async fn ends_before_initialize(terminate: &str, headline: &str) -> Option<AcpError> {
    let script = format!(
        r#"process.stderr.write("Invalid project config: Unrecognized key in cli.json\nAuthorization: Bearer secret-token-value\n", () => {{ {terminate}; }});"#
    );
    let agents = Agents::scripted(&script).await?;
    let runtime = agents.make(agents.options(&[])).await;
    let error = within(runtime.start()).await.unwrap_err();
    let stderr =
        "Invalid project config: Unrecognized key in cli.json\nAuthorization: Bearer [redacted]";
    assert_eq!(error.tag(), "AcpProcessExitedError");
    assert_eq!(error.details.stderr.as_deref(), Some(stderr));
    assert_eq!(error.to_string(), format!("{headline}\n{stderr}"));
    let pid = error.details.pid.unwrap().to_string();
    let started: Vec<_> = agents.processes().into_iter().map(|(pid, _)| pid).collect();
    assert_eq!(started, [pid]);
    agents.close(&runtime).await;
    Some(error)
}

// AcpJsonRpcConnection.test.ts:463 "exit code"
#[tokio::test]
async fn retains_the_exit_code_and_sanitized_stderr_when_acp_exits_before_initialize() {
    let headline = "ACP process exited with code 1";
    if let Some(error) = ends_before_initialize("process.exit(1)", headline).await {
        assert_eq!(error.details.exit_code, Some(1));
        assert_eq!(error.details.signal, None);
    }
}

// AcpJsonRpcConnection.test.ts:463 "signal"
#[cfg(unix)]
#[tokio::test]
async fn retains_the_signal_and_sanitized_stderr_when_acp_exits_before_initialize() {
    let terminate = "process.kill(process.pid, 'SIGTERM')";
    let headline = "ACP process exited after signal SIGTERM";
    if let Some(error) = ends_before_initialize(terminate, headline).await {
        assert_eq!(error.details.exit_code, None);
        assert_eq!(error.details.signal.as_deref(), Some("SIGTERM"));
        assert_eq!(
            error.cause.as_deref(),
            Some("Process interrupted due to receipt of signal: 'SIGTERM'")
        );
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Hold {
    RequestLog,
    ProtocolLog,
    /// TypeScript holds the prompt in the scheduler: here its task may not have run yet.
    Nowhere,
}

/// `promptThenCancel`
async fn prompt_then_cancel(agents: &Agents, cancel_behavior: AcpCancelBehavior, hold: Hold) {
    let request_log = agents.path(&format!("{cancel_behavior:?}-{hold:?}.ndjson"));
    let (held, released) = (AcpDeferred::new(), AcpDeferred::new());
    let mut options = agents.options(&[
        COMPLETES_ON_CANCEL,
        ("T3_ACP_REQUEST_LOG_PATH", request_log.to_str().unwrap()),
    ]);
    options.cancel_behavior = Some(cancel_behavior);
    options.interrupt_prompt_on_cancel = Some(false);
    match hold {
        Hold::RequestLog => {
            options.request_logger = Some(holding(is_prompt_started, &held, &released));
        }
        Hold::ProtocolLog => {
            options.protocol_logging = Some(holding_outgoing("session/prompt", &held, &released));
        }
        Hold::Nowhere => {}
    }
    let runtime = agents.make(options).await;
    let events = Events::of(&runtime);
    within(runtime.start()).await.unwrap();
    let dispatched = AcpDeferred::new();
    let first = start_prompt(&runtime, "first", Some(&dispatched));
    within(dispatched.wait()).await;
    if hold != Hold::Nowhere {
        within(held.wait()).await;
    }
    let cancellation = cancel(&runtime);
    if hold != Hold::Nowhere {
        // Whatever was queued before it reaches the agent first.
        round_trip(&runtime).await;
        released.succeed(());
    }
    events.until(cancel_received).await;
    within(runtime.request("_test/finish-cancel", json!({})))
        .await
        .unwrap();
    round_trip(&runtime).await;
    let expected = ["session/prompt", "session/cancel", "_test/finish-cancel"];
    assert_eq!(
        received_methods(&request_log, &expected),
        expected,
        "{cancel_behavior:?} {hold:?}"
    );
    assert_eq!(joined(first).await, Ok(native_cancel()));
    joined(cancellation).await.unwrap();
    agents.close(&runtime).await;
}

// AcpJsonRpcConnection.test.ts:1610, its six cases
#[tokio::test]
async fn sends_a_prompt_before_a_cancel_issued_while_it_is_held() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    for cancel_behavior in [
        AcpCancelBehavior::Interrupt,
        AcpCancelBehavior::WaitForPrompt,
    ] {
        for hold in [Hold::RequestLog, Hold::ProtocolLog, Hold::Nowhere] {
            prompt_then_cancel(&agents, cancel_behavior, hold).await;
        }
    }
}

// AcpJsonRpcConnection.test.ts:1631. TypeScript moves a test clock by 30 minutes.
#[tokio::test]
async fn fails_startup_when_the_agent_never_answers_initialize() {
    // A live child that reads stdin and never replies, like one stuck in disk sleep.
    let Some(agents) = Agents::scripted("process.stdin.resume()").await else {
        return;
    };
    let mut options = agents.options(&[]);
    options.startup_timeout = Some(Duration::from_millis(500));
    let requests = Requests::of(&mut options);
    let runtime = agents.make(options).await;
    assert!(within(runtime.start()).await.is_err());
    assert_eq!(requests.started(), ["initialize"]);
    agents.close(&runtime).await;
}

// AcpJsonRpcConnection.test.ts:1651
#[tokio::test]
async fn sends_a_cancel_after_the_cancel_timeout_when_its_prompt_never_goes_out() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let request_log = agents.path("requests.ndjson");
    let mut options = agents.options(&[("T3_ACP_REQUEST_LOG_PATH", request_log.to_str().unwrap())]);
    options.interrupt_prompt_on_cancel = Some(false);
    options.cancel_timeout = Some(Duration::from_millis(50));
    options.request_logger = Some(holding(
        is_prompt_started,
        &AcpDeferred::new(),
        &AcpDeferred::new(),
    ));
    let runtime = agents.make(options).await;
    within(runtime.start()).await.unwrap();
    let dispatched = AcpDeferred::new();
    let first = start_prompt(&runtime, "first", Some(&dispatched));
    within(dispatched.wait()).await;
    within(runtime.cancel()).await.unwrap();
    round_trip(&runtime).await;
    assert_eq!(
        received_methods(&request_log, &["session/prompt", "session/cancel"]),
        ["session/cancel"]
    );
    first.abort();
    agents.close(&runtime).await;
}

// AcpJsonRpcConnection.test.ts:1672
#[tokio::test]
async fn sends_a_cancel_before_the_next_prompt_when_the_one_it_waited_for_never_went_out() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let request_log = agents.path("requests.ndjson");
    let mut options = agents.options(&[("T3_ACP_REQUEST_LOG_PATH", request_log.to_str().unwrap())]);
    options.interrupt_prompt_on_cancel = Some(false);
    let prompts = AtomicUsize::new(0);
    options.request_logger = Some(holding(
        move |event| is_prompt_started(event) && prompts.fetch_add(1, Ordering::SeqCst) == 0,
        &AcpDeferred::new(),
        &AcpDeferred::new(),
    ));
    let (held, released) = (AcpDeferred::new(), AcpDeferred::new());
    options.protocol_logging = Some(holding_outgoing("session/cancel", &held, &released));
    let runtime = agents.make(options).await;
    let _events = Events::of(&runtime);
    within(runtime.start()).await.unwrap();
    let dispatched = AcpDeferred::new();
    let first = start_prompt(&runtime, "first", Some(&dispatched));
    within(dispatched.wait()).await;
    let cancellation = cancel(&runtime);
    // The cancel holds the dispatch permit before the first prompt ends.
    within(async {
        let permit = &runtime.state().core.prompt_dispatch_permit;
        while permit.take_if_available().is_some() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    let next = start_prompt(&runtime, "next", None);
    // The first prompt ends before it is queued, which releases the cancel's wait.
    first.abort();
    within(held.wait()).await;
    round_trip(&runtime).await;
    released.succeed(());
    joined(cancellation).await.unwrap();
    joined(next).await.unwrap();
    assert_eq!(
        received_methods(&request_log, &["session/prompt", "session/cancel"]),
        ["session/cancel", "session/prompt"]
    );
    agents.close(&runtime).await;
}
