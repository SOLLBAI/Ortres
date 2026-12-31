#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

use std::future::{pending, ready};

use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _};
use serde_json::json;

use super::*;
use crate::acp_client::tests::{Seen, connect, seen, success};
use crate::acp_connection::AcpConnectionOptions;
use crate::acp_connection::tests::{Peer, within};
use crate::provider_acp::server_adapter::AcpClientInfo;
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::AcpSpawnInput;
use crate::server_acp_session_router::{AcpRoutedSessionCallbacks, make_acp_session_router};
use crate::server_acp_session_runtime::AcpProcessGroupTerminationError;
use crate::server_acp_session_runtime::connection::AcpAgentProcess;
use crate::server_acp_session_runtime::load_gate::SessionLoadGate;

pub(crate) const ROOT: &str = "mock-session-1";

/// Puts its stderr on every error.
struct FakeProcess;

impl AcpAgentProcess for FakeProcess {
    fn enrich_exit_error(&self, mut error: AcpError) -> BoxFuture<'_, AcpError> {
        error.details.stderr = Some("stderr".to_owned());
        ready(error).boxed()
    }

    fn kill(&self) -> BoxFuture<'_, ()> {
        ready(()).boxed()
    }

    fn terminate_process_group(
        &self,
    ) -> BoxFuture<'_, Result<(), AcpProcessGroupTerminationError>> {
        ready(Ok(())).boxed()
    }
}

pub(crate) fn options() -> AcpSessionRuntimeOptions {
    AcpSessionRuntimeOptions::new(
        AcpSpawnInput {
            command: "agent".to_owned(),
            args: Vec::new(),
            cwd: String::new(),
            env: None,
            extend_env: None,
            shell: None,
        },
        AcpClientInfo {
            name: "t3-test".to_owned(),
            title: None,
            version: "0.0.0".to_owned(),
        },
    )
}

pub(crate) async fn runtime(options: AcpSessionRuntimeOptions) -> (AcpRuntimeState, Peer) {
    let core = AcpRuntimeCore::make(options);
    let scope = AcpScope::make();
    let hooks = core.connection_hooks(scope.clone());
    let (client, peer) = connect(AcpConnectionOptions {
        on_termination: Some(hooks.on_termination),
        ..AcpConnectionOptions::default()
    });
    let connection = AcpRuntimeConnection {
        acp: Arc::new(client),
        process: Arc::new(FakeProcess),
        stderr_failure: AcpDeferred::new(),
        route: None,
        shared_process_key: None,
        initialize_state: None,
    };
    (AcpRuntimeState::make(core, connection, scope).await, peer)
}

pub(crate) fn started(session_id: &str) -> AcpSessionRuntimeStartResult {
    AcpSessionRuntimeStartResult {
        session_id: session_id.to_owned(),
        initialize_result: json!({}),
        session_setup_result: json!({}),
    }
}

fn core() -> Arc<AcpRuntimeCore> {
    let core = AcpRuntimeCore::make(options());
    *lock(&core.start_state) = AcpStartState::Started(started(ROOT));
    core
}

/// The events that are queued now.
pub(crate) fn queued(core: &AcpRuntimeCore) -> Vec<Value> {
    let mut events = core.get_events();
    std::iter::from_fn(|| events.next().now_or_never().flatten())
        .map(|event| match event {
            AcpSessionRuntimeEvent::Parsed(event) => event.to_json(),
            AcpSessionRuntimeEvent::EventStreamBarrier { .. } => {
                json!({ "_tag": "EventStreamBarrier" })
            }
            AcpSessionRuntimeEvent::ConnectionTerminated { error } => {
                json!({ "_tag": "ConnectionTerminated", "error": error.to_string() })
            }
            AcpSessionRuntimeEvent::SessionSetupAdopted { .. } => {
                json!({ "_tag": "SessionSetupAdopted" })
            }
        })
        .collect()
}

pub(crate) fn tags(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .map(|event| event["_tag"].as_str().unwrap())
        .collect()
}

pub(crate) fn update(session_id: &str, update: Value) -> Value {
    json!({ "sessionId": session_id, "update": update })
}

fn text(session_id: &str, text: &str) -> Value {
    update(
        session_id,
        json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": text },
        }),
    )
}

fn commands(session_id: &str, name: &str) -> Value {
    update(
        session_id,
        json!({
            "sessionUpdate": "available_commands_update",
            "availableCommands": [{ "name": name, "description": "Native command" }],
        }),
    )
}

fn mode(session_id: &str, mode_id: &str) -> Value {
    update(
        session_id,
        json!({ "sessionUpdate": "current_mode_update", "currentModeId": mode_id }),
    )
}

pub(crate) fn config(session_id: &str, mode_id: &str, model: &str) -> Value {
    let select = |id: &str, current: &str, values: [&str; 2]| {
        json!({
            "id": id,
            "name": id,
            "category": id,
            "type": "select",
            "currentValue": current,
            "options": values.map(|value| json!({ "value": value, "name": value })),
        })
    };
    update(
        session_id,
        json!({
            "sessionUpdate": "config_option_update",
            "configOptions": [
                select("mode", mode_id, ["ask", "code"]),
                select("model", model, ["default", "gpt-5.4"]),
            ],
        }),
    )
}

#[test]
fn discarded_events_leave_the_projected_state_alone() {
    let core = core();
    core.process_session_update(&config(ROOT, "ask", "default"));
    core.discard_events();
    core.process_session_update(&config(ROOT, "code", "gpt-5.4"));
    assert!(core.events.is_closed());
    assert!(queued(&core).is_empty());
    assert_eq!(core.mode_state().unwrap().current_mode_id, "code");
    assert_eq!(core.config_options()[1]["currentValue"], "gpt-5.4");
}

// AcpJsonRpcConnection.test.ts:182, both setup methods: the state does not know them apart
#[test]
fn buffers_root_metadata_while_startup_is_still_pending() {
    let core = AcpRuntimeCore::make(options());
    *lock(&core.start_state) = AcpStartState::Starting(AcpDeferred::new());
    let mut sent = Vec::new();
    for (session_id, command, mode_id, model) in [
        (ROOT, "plan", "code", "gpt-5.4"),
        ("child-session", "foreign-command", "ask", "default"),
    ] {
        sent.push(commands(session_id, command));
        sent.push(config(session_id, mode_id, model));
        core.receive_session_update(sent[sent.len() - 2].clone());
        core.receive_session_update(sent[sent.len() - 1].clone());
        core.receive_session_update(text(session_id, "Startup transcript must not replay."));
    }
    assert!(queued(&core).is_empty());
    let metadata = core.take_startup_metadata();
    assert_eq!(metadata, sent);
    assert!(core.take_startup_metadata().is_empty());

    *lock(&core.start_state) = AcpStartState::Started(started(ROOT));
    for notification in metadata.iter().filter(|it| it["sessionId"] == ROOT) {
        core.process_session_update(notification);
    }
    let events = queued(&core);
    assert_eq!(
        tags(&events),
        [
            "AvailableCommandsUpdated",
            "ModeChanged",
            "ConfigOptionsUpdated"
        ]
    );
    assert_eq!(
        events[0]["availableCommands"],
        json!([{ "name": "plan", "description": "Native command" }])
    );
    assert_eq!(core.mode_state().unwrap().current_mode_id, "code");
    assert_eq!(events[2]["configOptions"], json!(*core.config_options()));
    assert_eq!(core.config_options()[1]["currentValue"], "gpt-5.4");
}

#[test]
fn keeps_the_newest_startup_metadata_of_each_kind_and_at_most_32() {
    let core = AcpRuntimeCore::make(options());
    *lock(&core.start_state) = AcpStartState::Starting(AcpDeferred::new());
    core.receive_session_update(mode(ROOT, "ask"));
    core.receive_session_update(commands(ROOT, "plan"));
    core.receive_session_update(mode(ROOT, "code"));
    assert_eq!(
        core.take_startup_metadata(),
        [commands(ROOT, "plan"), mode(ROOT, "code")]
    );
    let sessions: Vec<String> = (0..40).map(|index| format!("session-{index}")).collect();
    for session_id in &sessions {
        core.receive_session_update(mode(session_id, "ask"));
    }
    let kept = core.take_startup_metadata();
    assert_eq!(kept.len(), MAX_STARTUP_METADATA_UPDATES);
    assert_eq!(kept[0]["sessionId"], sessions[8]);
    assert_eq!(kept[31]["sessionId"], sessions[39]);
}

// AcpJsonRpcConnection.test.ts:243, the live notification; the config request is task 19
#[tokio::test]
async fn publishes_model_changes_of_live_notifications() {
    let (state, peer) = runtime(options()).await;
    let core = &state.core;
    *lock(&core.start_state) = AcpStartState::Started(started(ROOT));
    let mut changes = core.config_option_changes();
    assert_eq!(within(changes.next()).await, Some(Vec::new()));
    let mut updates = core.get_events();
    peer.send(&json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": config(ROOT, "code", "gpt-5.4"),
    }));
    let options = loop {
        if let Some(AcpSessionRuntimeEvent::Parsed(event)) = within(updates.next()).await
            && event.to_json()["_tag"] == "ConfigOptionsUpdated"
        {
            break event.to_json()["configOptions"].clone();
        }
    };
    assert_eq!(options, json!(*core.config_options()));
    assert_eq!(within(changes.next()).await, options.as_array().cloned());
    assert_eq!(core.config_option_update_count(), 1);
    assert_eq!(core.session_change_count(), 1);
    core.receive_session_update(mode(ROOT, "ask"));
    assert_eq!(core.config_option_update_count(), 1);
    assert_eq!(core.session_change_count(), 2);
}

// AcpJsonRpcConnection.test.ts:878
#[test]
fn drops_session_updates_emitted_for_a_child_session() {
    let core = core();
    core.receive_session_update(text(ROOT, "root before child "));
    core.receive_session_update(text("child-session", "child text"));
    core.receive_session_update(update(
        "child-session",
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "child-tool",
            "title": "Child tool",
            "kind": "execute",
            "status": "completed",
        }),
    ));
    core.receive_session_update(text(ROOT, "root after child"));
    core.project(AcpSessionUpdateState::close_active_assistant_segment);
    let events = queued(&core);
    assert_eq!(
        tags(&events),
        [
            "AssistantItemStarted",
            "ContentDelta",
            "ContentDelta",
            "AssistantItemCompleted"
        ]
    );
    assert_eq!(events[1]["text"], "root before child ");
    assert_eq!(events[2]["text"], "root after child");
}

// AcpJsonRpcConnection.test.ts:1419
#[test]
fn ignores_replay_updates_during_a_load() {
    let core = core();
    *lock(&core.session_load_gate) = Some(SessionLoadGate {
        active: true,
        session_id: ROOT.to_owned(),
        last_activity_at: None,
        idle_gap: Duration::from_secs(2),
        initialize_result: json!({}),
        candidate_config_options: None,
    });
    core.receive_session_update(text("other-session", "not the loading one"));
    assert_eq!(
        lock(&core.session_load_gate)
            .as_ref()
            .unwrap()
            .last_activity_at,
        None
    );
    let mut replay = text(ROOT, "replayed assistant text");
    replay["_meta"] = json!({ "isReplay": true });
    core.receive_session_update(replay);
    core.receive_session_update(text(ROOT, "unmarked replay"));
    let options = config(ROOT, "code", "gpt-5.4");
    core.receive_session_update(options.clone());
    let gate = lock(&core.session_load_gate).take().unwrap();
    assert!(gate.last_activity_at.is_some());
    assert_eq!(
        gate.candidate_config_options.as_deref(),
        options["update"]["configOptions"]
            .as_array()
            .map(Vec::as_slice)
    );
    assert!(queued(&core).is_empty());
    assert!(core.config_options().is_empty());

    // The load is over: a marked replay is still no news.
    let mut replay = text(ROOT, "replayed assistant text");
    replay["_meta"] = json!({ "isReplay": true });
    core.receive_session_update(replay);
    core.receive_session_update(text(ROOT, "live"));
    assert_eq!(
        tags(&queued(&core)),
        ["AssistantItemStarted", "ContentDelta"]
    );
}

#[tokio::test]
async fn updates_wait_for_the_permit_without_holding_up_the_connection() {
    let (state, mut peer) = runtime(options()).await;
    let core = &state.core;
    *lock(&core.start_state) = AcpStartState::Started(started(ROOT));
    let permit = core.take_notification_permit().await;
    peer.send(&json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": commands(ROOT, "plan"),
    }));
    // The connection answers a request it reads after the update.
    let (answer, ()) = within(async {
        tokio::join!(
            state.connection.acp.raw_request("x/echo", json!({})),
            async {
                let request = peer.recv().await;
                peer.send(&success(&request, json!({})));
            }
        )
    })
    .await;
    assert_eq!(answer, Ok(json!({})));
    assert!(queued(core).is_empty());
    let mut waiting = Box::pin(core.take_notification_permit());
    assert!((&mut waiting).now_or_never().is_none());
    drop(permit);
    let _permit = within(waiting).await;
    assert_eq!(tags(&queued(core)), ["AvailableCommandsUpdated"]);
}

#[test]
fn drops_agent_text_while_no_prompt_is_open_for_it() {
    let core = core();
    core.assistant_updates_open.store(false, Ordering::SeqCst);
    core.receive_session_update(text(ROOT, "late text"));
    let mut thought = text(ROOT, "late thought");
    thought["update"]["sessionUpdate"] = json!("agent_thought_chunk");
    core.receive_session_update(thought);
    core.receive_session_update(commands(ROOT, "plan"));
    assert_eq!(tags(&queued(&core)), ["AvailableCommandsUpdated"]);
}

#[tokio::test]
async fn the_first_termination_wins_and_later_callers_wait_for_it() {
    let reported: Seen<AcpError> = Seen::default();
    let allowed = AcpDeferred::new();
    let mut options = options();
    options.on_termination = Some({
        let (reported, allowed) = (Arc::clone(&reported), allowed.clone());
        Arc::new(move |error| {
            lock(&reported).push(error);
            let allowed = allowed.clone();
            Box::pin(async move { allowed.wait().await })
        })
    });
    let core = AcpRuntimeCore::make(options);
    *lock(&core.start_state) = AcpStartState::Started(started(ROOT));
    core.receive_session_update(text(ROOT, "text"));
    let first = AcpError::input_stream_ended();
    let mut recording = Box::pin(core.record_termination(first.clone()));
    assert!((&mut recording).now_or_never().is_none());
    let mut later = Box::pin(core.record_termination(AcpError::transport("later", "")));
    assert!((&mut later).now_or_never().is_none());
    allowed.succeed(());
    within(recording).await;
    within(later).await;
    assert_eq!(seen(&reported), std::slice::from_ref(&first));

    core.receive_session_update(text(ROOT, "after the end"));
    assert_eq!(
        tags(&queued(&core)),
        [
            "AssistantItemStarted",
            "ContentDelta",
            "AssistantItemCompleted",
            "ConnectionTerminated"
        ]
    );
    assert_eq!(core.ensure_connected(), Err(first.clone()));
    assert_eq!(core.get_started_state(), Err(first));
}

#[tokio::test]
async fn requests_after_a_normal_close_say_so() {
    let (state, _peer) = runtime(options()).await;
    let core = &state.core;
    assert_eq!(
        core.get_started_state().unwrap_err().details.detail,
        Some("ACP session runtime has not been started".to_owned())
    );
    *lock(&core.start_state) = AcpStartState::Started(started(ROOT));
    assert_eq!(core.get_started_state(), Ok(started(ROOT)));
    within(state.runtime_scope.close()).await;
    within(core.runtime_closed.wait()).await;
    within(core.record_termination(AcpError::input_stream_ended())).await;
    assert!(queued(core).is_empty());
    let closed = AcpError::transport("The ACP session runtime is closed.", "");
    assert_eq!(core.ensure_connected(), Err(closed));
}

#[tokio::test]
async fn the_end_of_the_connection_is_recorded() {
    let (state, mut peer) = runtime(options()).await;
    let mut events = state.core.get_events();
    peer.end_input();
    let Some(AcpSessionRuntimeEvent::ConnectionTerminated { error }) = within(events.next()).await
    else {
        panic!("the end was not reported");
    };
    assert_eq!(state.core.ensure_connected(), Err(error));
}

pub(crate) type Logged = Seen<AcpSessionRequestLogEvent>;

pub(crate) fn logging_options() -> (Logged, AcpSessionRuntimeOptions) {
    let logged = Logged::default();
    let mut options = options();
    let log = Arc::clone(&logged);
    options.request_logger = Some(Arc::new(move |event| {
        lock(&log).push(event);
        Box::pin(ready(()))
    }));
    (logged, options)
}

fn statuses(logged: &Logged) -> Vec<AcpSessionRequestStatus> {
    seen(logged).iter().map(|event| event.status).collect()
}

#[tokio::test]
async fn a_request_logs_the_given_payload_and_how_it_ended() {
    let (logged, options) = logging_options();
    let (state, mut peer) = runtime(options).await;
    let payload = json!({ "methodId": "test" });
    let request = state
        .connection
        .acp
        .raw_request("x/echo", json!({ "secret": 1 }));
    let (answer, ()) = within(async {
        tokio::join!(
            state.run_logged_session_write("x/echo", &payload, request),
            async {
                let request = peer.recv().await;
                peer.send(&success(&request, json!({ "ok": true })));
            }
        )
    })
    .await;
    assert_eq!(answer, Ok(json!({ "ok": true })));
    assert_eq!(state.core.session_change_count(), 1);

    let failure = AcpError::invalid_params("no");
    let error = within(state.run_logged_request("x/fail", &payload, ready(Err(failure))))
        .await
        .unwrap_err();
    assert_eq!(error.details.stderr.as_deref(), Some("stderr"));
    assert_eq!(state.core.session_change_count(), 1);
    let logged = seen(&logged);
    assert!(logged.iter().all(|event| event.payload == payload));
    let ends: Vec<_> = logged
        .iter()
        .map(|event| (event.status, event.result.clone(), event.cause.clone()))
        .collect();
    assert_eq!(
        ends,
        [
            (AcpSessionRequestStatus::Started, None, None),
            (
                AcpSessionRequestStatus::Succeeded,
                Some(json!({ "ok": true })),
                None
            ),
            (AcpSessionRequestStatus::Started, None, None),
            (AcpSessionRequestStatus::Failed, None, Some(error)),
        ]
    );
}

#[tokio::test]
async fn an_interrupted_request_is_logged_as_failed() {
    let (logged, mut options) = logging_options();
    let ended = AcpDeferred::new();
    let settle = ended.clone();
    let log = options.request_logger.take().unwrap();
    options.request_logger = Some(Arc::new(move |event| {
        let failed = event.status == AcpSessionRequestStatus::Failed;
        let logging = log(event);
        let settle = settle.clone();
        Box::pin(async move {
            logging.await;
            if failed {
                settle.succeed(());
            }
        })
    }));
    let (state, _peer) = runtime(options).await;
    let payload = json!({});
    let mut request = Box::pin(state.run_logged_request("x/wait", &payload, pending()));
    assert!((&mut request).now_or_never().is_none());
    drop(request);
    within(ended.wait()).await;
    assert_eq!(
        statuses(&logged),
        [
            AcpSessionRequestStatus::Started,
            AcpSessionRequestStatus::Failed
        ]
    );
}

#[tokio::test]
async fn a_refused_stderr_ends_a_request_only_with_a_stderr_handler() {
    let refusal = AcpError::transport("Sign in before continuing.", "");
    let mut with_handler = options();
    with_handler.on_stderr = Some(Arc::new(|_| Box::pin(ready(Ok(())))));
    let (state, _peer) = runtime(with_handler).await;
    state.connection.stderr_failure.succeed(refusal.clone());
    let error = within(state.run_logged_request("x/wait", &json!({}), pending()))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), refusal.to_string());

    let (state, _peer) = runtime(options()).await;
    state.connection.stderr_failure.succeed(refusal);
    let payload = json!({});
    let mut request = Box::pin(state.run_logged_request("x/wait", &payload, pending()));
    assert!((&mut request).now_or_never().is_none());
}

#[tokio::test]
async fn a_routed_session_claims_the_sessions_its_requests_name() {
    let router = make_acp_session_router();
    let callbacks = || AcpRoutedSessionCallbacks {
        on_incoming_request: None,
        on_outgoing_response: None,
        on_outgoing_response_failure: None,
        on_termination: Arc::new(|_| Box::pin(ready(()))),
    };
    // The oldest session gets what names no session; the second one must claim its own.
    let _first = router.register(callbacks());
    let second = Arc::new(router.register(callbacks()));
    let (state, peer) = runtime(options()).await;
    router.install(state.connection.acp.clone());
    let connection = AcpRuntimeConnection {
        route: Some(second),
        ..state.connection.clone()
    };
    let core = core();
    let routed = AcpRuntimeState::make(Arc::clone(&core), connection, AcpScope::make()).await;
    let answer = json!({ "sessionId": ROOT });
    within(routed.run_logged_request("session/new", &json!({}), ready(Ok(answer))))
        .await
        .unwrap();
    let mut events = core.get_events();
    peer.send(&json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": commands(ROOT, "plan"),
    }));
    let Some(AcpSessionRuntimeEvent::Parsed(event)) = within(events.next()).await else {
        panic!("the update did not reach the session");
    };
    assert_eq!(event.to_json()["_tag"], "AvailableCommandsUpdated");
}

#[tokio::test]
async fn a_startup_request_has_a_time_limit() {
    let mut options = options();
    options.startup_timeout = Some(Duration::ZERO);
    let (state, _peer) = runtime(options).await;
    let error = state
        .with_startup_timeout("session/new", pending::<Result<Value, AcpError>>())
        .await
        .unwrap_err();
    assert_eq!(
        error.details.detail.as_deref(),
        Some("session/new timed out waiting for RPC response")
    );
}
