#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! The agent is scripted: the test reads what it gets and writes what it answers.

use std::future::ready;
use std::sync::atomic::AtomicUsize;

use futures::{FutureExt as _, StreamExt as _};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::*;
use crate::acp_client::tests::{Seen, connect, initialize, seen, success};
use crate::acp_connection::AcpConnectionOptions;
use crate::acp_connection::tests::{Peer, within};
use crate::provider_acp::server_adapter::acp_session_runtime_options::AcpSessionRuntimeOptions;
use crate::provider_acp::server_adapter::acp_session_scope::AcpScope;
use crate::provider_acp::server_adapter::{
    AcpCallback, AcpProtocolLogEvent, AcpProtocolLogging, AcpSessionRequestLogEvent,
    AcpSessionRequestStatus,
};
use crate::server_acp_session_runtime::connection::{
    AcpAgentProcess, AcpRuntimeConnection, AcpStartState,
};
use crate::server_acp_session_runtime::state::tests::{ROOT, options, started, update};

#[derive(Default)]
struct FakeProcess {
    kills: AtomicUsize,
}

impl AcpAgentProcess for FakeProcess {
    fn enrich_exit_error(&self, error: AcpError) -> BoxFuture<'_, AcpError> {
        ready(error).boxed()
    }

    fn kill(&self) -> BoxFuture<'_, ()> {
        self.kills.fetch_add(1, Ordering::SeqCst);
        ready(()).boxed()
    }

    fn terminate_process_group(
        &self,
    ) -> BoxFuture<'_, Result<(), AcpProcessGroupTerminationError>> {
        ready(Ok(())).boxed()
    }
}

/// A started runtime whose events a reader takes, as the adapter does.
struct Session {
    state: AcpRuntimeState,
    peer: Peer,
    process: Arc<FakeProcess>,
    events: mpsc::UnboundedReceiver<Value>,
}

async fn session(options: AcpSessionRuntimeOptions) -> Session {
    let core = AcpRuntimeCore::make(options);
    let scope = AcpScope::make();
    let hooks = core.connection_hooks(scope.clone());
    let (client, mut peer) = connect(AcpConnectionOptions {
        on_termination: Some(hooks.on_termination),
        protocol_logging: core.options.protocol_logging.clone().unwrap_or_default(),
        ..AcpConnectionOptions::default()
    });
    initialize(client.agent(), &mut peer, json!({ "protocolVersion": 1 })).await;
    let process = Arc::new(FakeProcess::default());
    let connection = AcpRuntimeConnection {
        acp: Arc::new(client),
        process: process.clone(),
        stderr_failure: AcpDeferred::new(),
        route: None,
        shared_process_key: None,
        initialize_state: None,
    };
    let state = AcpRuntimeState::make(core, connection, scope).await;
    *lock(&state.core.start_state) = AcpStartState::Started(started(ROOT));
    let (sender, events) = mpsc::unbounded_channel();
    let mut stream = state.core.get_events();
    tokio::spawn(async move {
        while let Some(event) = stream.next().await {
            let event = match event {
                AcpSessionRuntimeEvent::Parsed(event) => event.to_json(),
                AcpSessionRuntimeEvent::EventStreamBarrier { acknowledge } => {
                    acknowledge.succeed(());
                    continue;
                }
                AcpSessionRuntimeEvent::ConnectionTerminated { error } => json!({
                    "_tag": "ConnectionTerminated",
                    "method": error.method,
                    "error": error.to_string(),
                }),
                AcpSessionRuntimeEvent::SessionSetupAdopted { .. } => {
                    json!({ "_tag": "SessionSetupAdopted" })
                }
            };
            let _ = sender.send(event);
        }
    });
    Session {
        state,
        peer,
        process,
        events,
    }
}

impl Session {
    fn prompt(&self, text: &str) -> (JoinHandle<Result<Value, AcpError>>, AcpDeferred) {
        let dispatched = AcpDeferred::new();
        let options = AcpPromptOptions {
            dispatched: Some(dispatched.clone()),
            released: None,
        };
        (self.prompt_with(text, options), dispatched)
    }

    fn prompt_with(
        &self,
        text: &str,
        options: AcpPromptOptions,
    ) -> JoinHandle<Result<Value, AcpError>> {
        let state = self.state.clone();
        let payload = json!({ "prompt": [{ "type": "text", "text": text }] });
        tokio::spawn(async move { state.prompt(payload, options).await })
    }

    fn cancel(&self) -> JoinHandle<Result<(), AcpError>> {
        let state = self.state.clone();
        tokio::spawn(async move { state.cancel().await })
    }

    /// Reads the next message, which must have this method.
    async fn next(&mut self, method: &str) -> Value {
        let message = self.peer.recv().await;
        assert_eq!(message["method"], method, "{message}");
        message
    }

    /// Whatever was queued before it reaches the agent first, so this shows that nothing was.
    async fn round_trip(&mut self) {
        let acp = Arc::clone(&self.state.connection.acp);
        let answer =
            tokio::spawn(async move { acp.raw_request("_test/environment", json!({})).await });
        let request = self.next("_test/environment").await;
        self.peer.send(&success(&request, json!({})));
        joined(answer).await.unwrap();
    }

    fn send_update(&self, value: Value) {
        self.peer.send(&json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": update(ROOT, value),
        }));
    }

    /// The events up to the first one with this tag.
    async fn events_until(&mut self, tag: &str) -> Vec<Value> {
        let mut events = Vec::new();
        loop {
            let event = within(self.events.recv()).await.unwrap();
            let last = event["_tag"] == tag;
            events.push(event);
            if last {
                return events;
            }
        }
    }
}

async fn joined<T>(task: JoinHandle<T>) -> T {
    within(task).await.unwrap()
}

fn text_chunk(text: &str) -> Value {
    json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } })
}

fn end_turn() -> Value {
    json!({ "stopReason": "end_turn" })
}

fn native_cancel() -> Value {
    json!({ "stopReason": "cancelled", "_meta": { "nativeCancel": true } })
}

fn waiting_for_prompt() -> AcpSessionRuntimeOptions {
    AcpSessionRuntimeOptions {
        cancel_behavior: Some(AcpCancelBehavior::WaitForPrompt),
        ..options()
    }
}

fn is_prompt_started(event: &AcpSessionRequestLogEvent) -> bool {
    event.method == "session/prompt" && event.status == AcpSessionRequestStatus::Started
}

fn logs_outgoing(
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
        Box::pin(async move { released.wait().await })
    })
}

// AcpJsonRpcConnection.test.ts:257
#[tokio::test]
async fn waits_for_native_cancellation_and_drains_final_updates_before_another_prompt() {
    let logged: Seen<AcpSessionRequestLogEvent> = Seen::default();
    let mut options = waiting_for_prompt();
    let log = Arc::clone(&logged);
    options.request_logger = Some(Arc::new(move |event| {
        lock(&log).push(event);
        ready(()).boxed()
    }));
    let prompts = || {
        seen(&logged)
            .iter()
            .filter(|event| is_prompt_started(event))
            .count()
    };
    let mut session = session(options).await;
    let tool = |status: &str, output: &str| {
        json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "tool-1",
            "title": "Terminal",
            "kind": "execute",
            "status": status,
            "rawOutput": { "stdout": output },
        })
    };

    let (first, _) = session.prompt("first");
    let request = session.next("session/prompt").await;
    assert_eq!(request["params"]["sessionId"], ROOT);
    session.send_update(tool("in_progress", ""));
    session.events_until("ToolCallUpdated").await;
    let cancellation = session.cancel();
    session.next("session/cancel").await;
    let (replacement, _) = session.prompt("second");
    session.round_trip().await;
    assert!(!first.is_finished());
    assert!(!cancellation.is_finished());
    assert_eq!(prompts(), 1);

    session.send_update(tool("failed", "Cancelled."));
    session.send_update(text_chunk("Request cancelled."));
    session.peer.send(&success(&request, native_cancel()));
    assert_eq!(joined(cancellation).await, Ok(()));
    assert_eq!(joined(first).await, Ok(native_cancel()));
    let events = session.events_until("AssistantItemCompleted").await;
    let tags: Vec<_> = events
        .iter()
        .map(|event| event["_tag"].as_str().unwrap())
        .collect();
    assert_eq!(
        tags,
        [
            "ToolCallUpdated",
            "AssistantItemStarted",
            "ContentDelta",
            "AssistantItemCompleted"
        ]
    );
    assert_eq!(events[0]["toolCall"]["status"], "failed");
    assert_eq!(events[2]["itemId"], events[3]["itemId"]);

    let request = session.next("session/prompt").await;
    assert_eq!(prompts(), 2);
    session.peer.send(&success(&request, end_turn()));
    assert_eq!(joined(replacement).await, Ok(end_turn()));
    assert_eq!(session.process.kills.load(Ordering::SeqCst), 0);
}

// AcpJsonRpcConnection.test.ts:400
#[tokio::test]
async fn retires_a_native_runtime_when_its_prompt_caller_is_interrupted() {
    let mut session = session(waiting_for_prompt()).await;
    let (prompt, dispatched) = session.prompt("first");
    within(dispatched.wait()).await;
    prompt.abort();
    let events = session.events_until("ConnectionTerminated").await;
    let terminated = events.last().unwrap();
    assert_eq!(terminated["method"], "session/prompt");
    assert_eq!(
        terminated["error"],
        "ACP transport operation failed for method session/prompt: The ACP prompt stopped before the agent confirmed completion."
    );
    let (next, _) = session.prompt("must not run");
    assert_eq!(joined(next).await, Err(prompt_stopped_error()));
    assert_eq!(session.process.kills.load(Ordering::SeqCst), 1);
}

#[derive(Clone, Copy, PartialEq)]
enum Hold {
    RequestLog,
    ProtocolLog,
    /// TypeScript holds the prompt in the scheduler: here its task may not have run yet.
    Nowhere,
}

async fn prompt_then_cancel(cancel_behavior: AcpCancelBehavior, hold: Hold) {
    let (held, released) = (AcpDeferred::new(), AcpDeferred::new());
    let mut options = AcpSessionRuntimeOptions {
        cancel_behavior: Some(cancel_behavior),
        interrupt_prompt_on_cancel: Some(false),
        ..options()
    };
    match hold {
        Hold::RequestLog => {
            options.request_logger = Some(holding(is_prompt_started, &held, &released));
        }
        Hold::ProtocolLog => {
            options.protocol_logging = Some(logs_outgoing("session/prompt", &held, &released));
        }
        Hold::Nowhere => {}
    }
    let mut session = session(options).await;
    let (prompt, dispatched) = session.prompt("first");
    within(dispatched.wait()).await;
    if hold != Hold::Nowhere {
        within(held.wait()).await;
    }
    let cancel = session.cancel();
    if hold != Hold::Nowhere {
        session.round_trip().await;
        released.succeed(());
    }
    let request = session.next("session/prompt").await;
    let cancelled = session.next("session/cancel").await;
    assert_eq!(cancelled["params"], json!({ "sessionId": ROOT }));
    session.peer.send(&success(&request, native_cancel()));
    assert_eq!(joined(prompt).await, Ok(native_cancel()));
    assert_eq!(joined(cancel).await, Ok(()));
}

// AcpJsonRpcConnection.test.ts:1610, its six cases
#[tokio::test]
async fn sends_a_prompt_before_a_cancel_issued_while_it_is_held() {
    for cancel_behavior in [
        AcpCancelBehavior::Interrupt,
        AcpCancelBehavior::WaitForPrompt,
    ] {
        for hold in [Hold::RequestLog, Hold::ProtocolLog, Hold::Nowhere] {
            prompt_then_cancel(cancel_behavior, hold).await;
        }
    }
}

// AcpJsonRpcConnection.test.ts:1651
#[tokio::test]
async fn sends_a_cancel_after_the_cancel_timeout_when_its_prompt_never_goes_out() {
    let mut options = options();
    options.interrupt_prompt_on_cancel = Some(false);
    options.cancel_timeout = Some(Duration::ZERO);
    options.request_logger = Some(holding(
        is_prompt_started,
        &AcpDeferred::new(),
        &AcpDeferred::new(),
    ));
    let mut session = session(options).await;
    let (_prompt, dispatched) = session.prompt("first");
    within(dispatched.wait()).await;
    assert_eq!(joined(session.cancel()).await, Ok(()));
    session.next("session/cancel").await;
}

// AcpJsonRpcConnection.test.ts:1672
#[tokio::test]
async fn sends_a_cancel_before_the_next_prompt_when_the_one_it_waited_for_never_went_out() {
    let mut options = options();
    options.interrupt_prompt_on_cancel = Some(false);
    let prompts = AtomicUsize::new(0);
    options.request_logger = Some(holding(
        move |event| is_prompt_started(event) && prompts.fetch_add(1, Ordering::SeqCst) == 0,
        &AcpDeferred::new(),
        &AcpDeferred::new(),
    ));
    let (held, released) = (AcpDeferred::new(), AcpDeferred::new());
    options.protocol_logging = Some(logs_outgoing("session/cancel", &held, &released));
    let mut session = session(options).await;
    let (first, dispatched) = session.prompt("first");
    within(dispatched.wait()).await;
    let cancel = session.cancel();
    // The cancel holds the dispatch permit before the first prompt ends.
    while session
        .state
        .core
        .prompt_dispatch_permit
        .take_if_available()
        .is_some()
    {
        tokio::task::yield_now().await;
    }
    let (next, _) = session.prompt("next");
    // The first prompt ends before it is queued, which releases the cancel's wait.
    first.abort();
    within(held.wait()).await;
    session.round_trip().await;
    released.succeed(());
    assert_eq!(joined(cancel).await, Ok(()));
    session.next("session/cancel").await;
    let request = session.next("session/prompt").await;
    assert_eq!(request["params"]["prompt"][0]["text"], "next");
    session.peer.send(&success(&request, end_turn()));
    assert_eq!(joined(next).await, Ok(end_turn()));
}

#[tokio::test]
async fn an_interrupting_cancel_ends_the_prompt_at_once() {
    let mut options = options();
    options.cancel_meta = Some(json!({ "reason": "user" }));
    let mut session = session(options).await;
    let (prompt, _) = session.prompt("first");
    session.next("session/prompt").await;
    assert_eq!(joined(session.cancel()).await, Ok(()));
    assert_eq!(
        joined(prompt).await,
        Ok(json!({ "stopReason": "cancelled" }))
    );
    let cancel = session.next("session/cancel").await;
    assert_eq!(
        cancel["params"],
        json!({ "sessionId": ROOT, "_meta": { "reason": "user" } })
    );
    assert_eq!(session.process.kills.load(Ordering::SeqCst), 0);
    assert_eq!(session.state.core.ensure_connected(), Ok(()));
}

#[tokio::test]
async fn a_cancel_without_a_prompt_leaves_the_session_usable() {
    for options in [options(), waiting_for_prompt()] {
        let mut session = session(options).await;
        assert_eq!(joined(session.cancel()).await, Ok(()));
        session.next("session/cancel").await;
        let (prompt, _) = session.prompt("next");
        let request = session.next("session/prompt").await;
        session.peer.send(&success(&request, end_turn()));
        assert_eq!(joined(prompt).await, Ok(end_turn()));
    }
}

#[tokio::test]
async fn stops_an_agent_that_does_not_finish_a_cancellation() {
    let mut options = waiting_for_prompt();
    options.cancel_timeout = Some(Duration::ZERO);
    let mut session = session(options).await;
    let (_prompt, _) = session.prompt("first");
    session.next("session/prompt").await;
    let error = joined(session.cancel()).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "ACP transport operation call-rpc failed for method session/cancel: The ACP agent did not finish cancellation. Its process was stopped."
    );
    assert_eq!(session.process.kills.load(Ordering::SeqCst), 1);
    assert_eq!(session.state.core.ensure_connected(), Err(error));
}

#[tokio::test]
async fn an_agent_that_ends_during_a_prompt_fails_it() {
    let mut session = session(options()).await;
    let (prompt, _) = session.prompt("first");
    session.next("session/prompt").await;
    session.peer.end_input();
    let error = joined(prompt).await.unwrap_err();
    session.events_until("ConnectionTerminated").await;
    assert_eq!(session.state.core.ensure_connected(), Err(error));
}

#[tokio::test]
async fn prompts_run_one_at_a_time_unless_the_running_one_is_released() {
    let mut session = session(options()).await;
    let released = AcpDeferred::new();
    let first = session.prompt_with(
        "first",
        AcpPromptOptions {
            dispatched: None,
            released: Some(released.clone()),
        },
    );
    let first_request = session.next("session/prompt").await;
    let (second, second_dispatched) = session.prompt("second");
    session.round_trip().await;
    assert!(!second_dispatched.is_done());
    released.succeed(());
    let second_request = session.next("session/prompt").await;
    assert_eq!(second_request["params"]["prompt"][0]["text"], "second");
    session.peer.send(&success(&second_request, end_turn()));
    assert_eq!(joined(second).await, Ok(end_turn()));
    assert!(!first.is_finished());
    session.peer.send(&success(&first_request, native_cancel()));
    assert_eq!(joined(first).await, Ok(native_cancel()));
}

#[tokio::test]
async fn a_drain_ends_once_the_reader_got_to_it_or_the_runtime_closed() {
    let core = AcpRuntimeCore::make(options());
    *lock(&core.start_state) = AcpStartState::Started(started(ROOT));
    core.process_session_update(&update(ROOT, text_chunk("text")));
    let mut events = core.get_events();
    let mut drain = Box::pin(core.drain_events());
    assert!((&mut drain).now_or_never().is_none());
    // The open text segment ends before the barrier.
    for tag in [
        "AssistantItemStarted",
        "ContentDelta",
        "AssistantItemCompleted",
    ] {
        let Some(AcpSessionRuntimeEvent::Parsed(event)) = within(events.next()).await else {
            panic!("expected {tag}");
        };
        assert_eq!(event.to_json()["_tag"], tag);
    }
    let Some(AcpSessionRuntimeEvent::EventStreamBarrier { acknowledge }) =
        within(events.next()).await
    else {
        panic!("expected the barrier");
    };
    assert!((&mut drain).now_or_never().is_none());
    acknowledge.succeed(());
    within(drain).await;
    assert!(!core.assistant_updates_open.load(Ordering::SeqCst));

    let mut drain = Box::pin(core.drain_events());
    assert!((&mut drain).now_or_never().is_none());
    core.runtime_closed.succeed(());
    within(drain).await;
}

#[tokio::test]
async fn only_an_owned_process_group_can_be_terminated() {
    let shared = session(options()).await.state;
    assert!(shared.terminate_process_group().is_none());
    let mut owned = options();
    owned.own_detached_process_group = Some(true);
    let mut state = session(owned).await.state;
    let terminating = state.terminate_process_group().unwrap();
    assert!(within(terminating).await.is_ok());
    state.connection.shared_process_key = Some("shared".to_owned());
    assert!(state.terminate_process_group().is_none());
}
