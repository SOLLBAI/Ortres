#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(clippy::result_large_err)]

use std::future::ready;
use std::time::Duration;

use futures::FutureExt as _;
use pretty_assertions::assert_eq;
use tokio::sync::mpsc;

use super::*;
use crate::acp_client::tests::{initialize, success};
use crate::acp_connection::tests::{Peer, within};
use crate::provider_acp::server_adapter::node_status::AcpDeferred;
use crate::server_acp_session_runtime::state::tests::{
    ROOT, config, options, queued, runtime, started, tags, update,
};

type Log = mpsc::UnboundedReceiver<AcpSessionRequestLogEvent>;

struct Loading {
    state: AcpRuntimeState,
    peer: Peer,
    log: Log,
}

/// A v1 agent that is initialized and has no session yet.
async fn loading(replay_idle_readiness: bool) -> Loading {
    let (logged, log) = mpsc::unbounded_channel();
    let mut options = options();
    options.session_load_replay_idle_gap = Some(Duration::from_millis(100));
    options.session_load_replay_idle_readiness = Some(replay_idle_readiness);
    options.request_logger = Some(Arc::new(move |event| {
        let _ = logged.send(event);
        Box::pin(ready(()))
    }));
    let (state, mut peer) = runtime(options).await;
    let agent = state.connection.acp.agent();
    initialize(agent, &mut peer, json!({ "protocolVersion": 1 })).await;
    Loading { state, peer, log }
}

fn request(session_id: &str) -> Value {
    json!({ "sessionId": session_id, "cwd": "/work", "mcpServers": [] })
}

async fn load(state: &AcpRuntimeState, session_id: &str) -> Result<Value, AcpError> {
    let initialized = json!({ "protocolVersion": 1 });
    state
        .run_load_session_with_replay_idle(request(session_id), &initialized)
        .await
}

/// What `start` does around a load.
async fn start(state: &AcpRuntimeState) -> Result<AcpSessionRuntimeStartResult, AcpError> {
    let core = &state.core;
    *lock(&core.start_state) = AcpStartState::Starting(AcpDeferred::new());
    let started = AcpSessionRuntimeStartResult {
        session_setup_result: load(state, ROOT).await?,
        ..started(ROOT)
    };
    let _permit = core.take_notification_permit().await;
    *lock(&core.start_state) = AcpStartState::Started(started.clone());
    let change_count = core.session_change_count();
    for notification in core.take_startup_metadata() {
        core.process_session_update(&notification);
    }
    state.follow_late_session_load(&started, Some(change_count));
    Ok(started)
}

fn notify(peer: &Peer, params: &Value) {
    peer.send(&json!({ "jsonrpc": "2.0", "method": "session/update", "params": params }));
}

fn replayed_text(session_id: &str) -> Value {
    update(
        session_id,
        json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "from the history" },
        }),
    )
}

fn refusal(request: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": request["id"],
        "error": { "code": -32603, "message": "cannot load" },
    })
}

fn setup() -> Value {
    json!({ "configOptions": config(ROOT, "code", "gpt-5.4")["update"]["configOptions"] })
}

async fn next(log: &mut Log, status: AcpSessionRequestStatus) -> AcpSessionRequestLogEvent {
    let event = log.recv().await.unwrap();
    assert_eq!((event.method.as_str(), event.status), (METHOD, status));
    event
}

/// A session that a quiet replay made usable, and the request the agent did not answer yet.
async fn provisional(loading: &mut Loading) -> (AcpSessionRuntimeStartResult, Value) {
    let Loading { state, peer, log } = loading;
    let (started, request) = tokio::join!(start(state), async {
        let request = peer.recv().await;
        notify(peer, &replayed_text(ROOT));
        request
    });
    let started = started.unwrap();
    assert_eq!(
        started.session_setup_result["_meta"]["t3SessionLoadReady"],
        "replay_idle"
    );
    next(log, AcpSessionRequestStatus::Started).await;
    let logged = next(log, AcpSessionRequestStatus::Succeeded).await;
    assert_eq!(logged.result, Some(started.session_setup_result.clone()));
    assert!(queued(&state.core).is_empty());
    (started, request)
}

fn current(state: &AcpRuntimeState) -> AcpSessionRuntimeStartResult {
    state.core.get_started_state().unwrap()
}

// AcpJsonRpcConnection.test.ts:1206
#[tokio::test(start_paused = true)]
async fn an_error_of_the_agent_fails_the_load() {
    let mut loading = loading(true).await;
    let (state, peer) = (&loading.state, &mut loading.peer);
    let (error, sent) = tokio::join!(load(state, "stale-session-id"), async {
        let request = peer.recv().await;
        peer.send(&refusal(&request));
        request
    });
    let error = error.unwrap_err();
    assert_eq!((error.tag(), error.code), ("AcpRequestError", -32603));
    assert_eq!(sent["method"], METHOD);
    assert_eq!(sent["params"], request("stale-session-id"));
    let log = &mut loading.log;
    let started = next(log, AcpSessionRequestStatus::Started).await;
    assert_eq!(started.payload, request("stale-session-id"));
    let failed = next(log, AcpSessionRequestStatus::Failed).await;
    assert_eq!(failed.cause, Some(error));
    assert!(lock(&state.core.session_load_gate).is_none());
}

// AcpJsonRpcConnection.test.ts:1234
#[tokio::test(start_paused = true)]
async fn adopts_an_answer_that_comes_after_replay_idle() {
    let mut loading = loading(true).await;
    let (started, request) = provisional(&mut loading).await;
    let core = &loading.state.core;
    assert!(core.config_options().is_empty());
    loading.peer.send(&success(&request, setup()));
    let logged = next(&mut loading.log, AcpSessionRequestStatus::Succeeded).await;
    assert_eq!(logged.result, Some(setup()));
    assert_eq!(logged.payload, super::tests::request(ROOT));
    assert_eq!(json!(*core.config_options()), setup()["configOptions"]);
    assert_eq!(core.mode_state().unwrap().current_mode_id, "code");
    assert_eq!(
        lock(&core.model_config_id).as_deref(),
        Some("model"),
        "the answer has a model option"
    );
    assert_eq!(
        current(&loading.state),
        AcpSessionRuntimeStartResult {
            session_setup_result: setup(),
            ..started
        }
    );
    let events = queued(core);
    let tags = tags(&events);
    assert!(tags.contains(&"ConfigOptionsUpdated"));
    assert_eq!(tags.last(), Some(&"SessionSetupAdopted"));
    assert!(lock(&core.late_session_load).is_none());
}

#[tokio::test(start_paused = true)]
async fn a_late_answer_with_only_modes_changes_the_mode() {
    let mut loading = loading(true).await;
    let (_, request) = provisional(&mut loading).await;
    let modes = json!({
        "currentModeId": "code",
        "availableModes": [{ "id": "ask", "name": "Ask" }, { "id": "code", "name": "Code" }],
    });
    let answer = json!({ "modes": modes });
    loading.peer.send(&success(&request, answer));
    next(&mut loading.log, AcpSessionRequestStatus::Succeeded).await;
    let core = &loading.state.core;
    assert_eq!(core.mode_state().unwrap().current_mode_id, "code");
    assert_eq!(tags(&queued(core)), ["ModeChanged", "SessionSetupAdopted"]);
}

// AcpJsonRpcConnection.test.ts:1266
#[tokio::test(start_paused = true)]
async fn a_selection_sent_before_the_late_answer_is_newer() {
    let mut loading = loading(true).await;
    let (started, late) = provisional(&mut loading).await;
    let Loading { state, peer, log } = &mut loading;
    let write = json!({ "sessionId": ROOT, "configId": "model", "value": "gpt-5.4" });
    let agent = state.connection.acp.agent();
    let method = "session/set_config_option";
    let set = state.run_logged_session_write(
        method,
        &write,
        agent.set_session_config_option(write.clone()),
    );
    let (set, ()) = tokio::join!(set, async {
        let request = peer.recv().await;
        peer.send(&success(&late, setup()));
        // The write is still pending when the late answer is dropped.
        assert_eq!(log.recv().await.unwrap().method, method);
        next(log, AcpSessionRequestStatus::Succeeded).await;
        peer.send(&success(&request, setup()));
    });
    assert!(set.is_ok());
    assert_eq!(current(state), started);
    assert!(state.core.config_options().is_empty());
    assert!(queued(&state.core).is_empty());
}

// AcpJsonRpcConnection.test.ts:1302
#[tokio::test(start_paused = true)]
async fn a_mode_change_before_the_late_answer_is_newer() {
    let mut loading = loading(true).await;
    let (started, late) = provisional(&mut loading).await;
    let core = &loading.state.core;
    let mode = json!({ "sessionUpdate": "current_mode_update", "currentModeId": "code" });
    notify(&loading.peer, &update(ROOT, mode));
    loading.peer.send(&success(&late, setup()));
    next(&mut loading.log, AcpSessionRequestStatus::Succeeded).await;
    // Without known modes the notification leaves the mode state as it is.
    assert_eq!(core.mode_state(), None);
    assert_eq!(current(&loading.state), started);
    assert!(core.config_options().is_empty());
}

// AcpJsonRpcConnection.test.ts:1345
#[tokio::test(start_paused = true)]
async fn startup_metadata_is_newer_than_the_late_answer() {
    let mut loading = loading(true).await;
    let Loading { state, peer, log } = &mut loading;
    let newer = config(ROOT, "ask", "default");
    let (started, late) = tokio::join!(start(state), async {
        let request = peer.recv().await;
        notify(peer, &newer);
        request
    });
    let started = started.unwrap();
    next(log, AcpSessionRequestStatus::Started).await;
    next(log, AcpSessionRequestStatus::Succeeded).await;
    peer.send(&success(&late, setup()));
    next(log, AcpSessionRequestStatus::Succeeded).await;
    let core = &state.core;
    assert_eq!(current(state), started);
    assert_eq!(
        json!(*core.config_options()),
        newer["update"]["configOptions"]
    );
    assert_eq!(core.mode_state().unwrap().current_mode_id, "ask");
}

// AcpJsonRpcConnection.test.ts:1388
#[tokio::test(start_paused = true)]
async fn a_candidate_that_fails_to_load_leaves_the_session_as_it_was() {
    let mut loading = loading(true).await;
    let Loading { state, peer, .. } = &mut loading;
    let core = &state.core;
    *lock(&core.start_state) = AcpStartState::Started(started(ROOT));
    core.process_session_update(&config(ROOT, "ask", "default"));
    queued(core);
    let before = core.config_options();
    let (error, ()) = tokio::join!(load(state, "candidate-session"), async {
        let request = peer.recv().await;
        notify(peer, &config("candidate-session", "code", "gpt-5.4"));
        peer.send(&refusal(&request));
    });
    assert_eq!(error.unwrap_err().tag(), "AcpRequestError");
    assert_eq!(core.config_options(), before);
    assert_eq!(core.mode_state().unwrap().current_mode_id, "ask");
    assert_eq!(current(state), started(ROOT));
    assert!(queued(core).is_empty());
}

// AcpJsonRpcConnection.test.ts:1421 and :1457
#[tokio::test(start_paused = true)]
async fn without_readiness_only_the_answer_counts_and_the_replay_is_dropped() {
    let mut loading = loading(false).await;
    let Loading { state, peer, .. } = &mut loading;
    let mut starting = Box::pin(start(state));
    assert!((&mut starting).now_or_never().is_none());
    let request = tokio::select! {
        _ = &mut starting => panic!("the load ended without an answer"),
        request = peer.recv() => request,
    };
    notify(peer, &replayed_text(ROOT));
    tokio::select! {
        _ = &mut starting => panic!("a quiet replay is not an answer"),
        () = tokio::time::sleep(Duration::from_secs(5)) => {}
    }
    peer.send(&success(&request, setup()));
    let started = starting.await.unwrap();
    assert_eq!(started.session_setup_result, setup());
    assert!(lock(&state.core.late_session_load).is_none());
    assert!(queued(&state.core).is_empty());
}

#[tokio::test(start_paused = true)]
async fn an_answer_without_config_options_gets_the_replayed_ones() {
    let mut loading = loading(false).await;
    let Loading { state, peer, .. } = &mut loading;
    *lock(&state.core.start_state) = AcpStartState::Started(started(ROOT));
    let replayed = config("other", "code", "gpt-5.4");
    let (answer, ()) = tokio::join!(load(state, "other"), async {
        let request = peer.recv().await;
        notify(peer, &replayed);
        peer.send(&success(&request, json!({ "configOptions": null })));
    });
    assert_eq!(
        answer.unwrap()["configOptions"],
        replayed["update"]["configOptions"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_load_without_an_answer_or_a_replay_times_out() {
    let mut loading = loading(true).await;
    let error = load(&loading.state, ROOT).await.unwrap_err();
    assert_eq!(
        error.details.detail.as_deref(),
        Some("session/load timed out waiting for RPC response or replay idle gap")
    );
    assert_eq!(error.method.as_deref(), Some(METHOD));
    next(&mut loading.log, AcpSessionRequestStatus::Started).await;
    let logged = next(&mut loading.log, AcpSessionRequestStatus::Failed).await;
    assert_eq!(logged.cause, Some(error));
}

#[tokio::test(start_paused = true)]
async fn a_late_answer_that_never_comes_is_logged() {
    let mut loading = loading(true).await;
    let (started, _) = provisional(&mut loading).await;
    let logged = next(&mut loading.log, AcpSessionRequestStatus::Failed).await;
    assert_eq!(
        logged.cause.unwrap().details.detail.as_deref(),
        Some("session/load timed out after replay idle")
    );
    assert_eq!(current(&loading.state), started);
}

#[tokio::test(start_paused = true)]
async fn a_new_load_cancels_the_wait_for_the_late_answer() {
    let mut loading = loading(true).await;
    let (started, late) = provisional(&mut loading).await;
    let Loading { state, peer, log } = &mut loading;
    let (error, ()) = tokio::join!(load(state, "other"), async {
        let request = next_load(peer).await;
        peer.send(&success(&late, setup()));
        peer.send(&refusal(&request));
    });
    assert!(error.is_err());
    next(log, AcpSessionRequestStatus::Started).await;
    next(log, AcpSessionRequestStatus::Failed).await;
    // The cancelled wait neither adopts nor logs anything.
    tokio::time::sleep(Duration::from_secs(120)).await;
    assert!(log.try_recv().is_err());
    assert_eq!(current(state), started);
    assert!(state.core.config_options().is_empty());
}

/// Skips the cancel notification of an interrupted request.
async fn next_load(peer: &mut Peer) -> Value {
    loop {
        let frame = peer.recv().await;
        if frame["method"] == METHOD {
            return frame;
        }
    }
}

#[tokio::test(start_paused = true)]
async fn an_interrupted_load_is_logged_and_opens_the_gate() {
    let mut loading = loading(true).await;
    let Loading { state, peer, log } = &mut loading;
    let mut loading_session = Box::pin(load(state, ROOT));
    tokio::select! {
        _ = &mut loading_session => panic!("nobody answered"),
        _ = peer.recv() => {}
    }
    drop(loading_session);
    assert!(lock(&state.core.session_load_gate).is_none());
    next(log, AcpSessionRequestStatus::Started).await;
    let logged = within(next(log, AcpSessionRequestStatus::Failed)).await;
    assert_eq!(logged.cause, None);
}

#[tokio::test(start_paused = true)]
async fn closing_the_runtime_ends_the_load() {
    let mut loading = loading(true).await;
    let Loading { state, peer, .. } = &mut loading;
    let (error, ()) = tokio::join!(load(state, ROOT), async {
        peer.recv().await;
        state.runtime_scope.close().await;
    });
    assert_eq!(
        error.unwrap_err().details.detail.as_deref(),
        Some("The ACP session runtime is closed.")
    );
}

#[tokio::test]
async fn adopting_a_replay_idle_answer_keeps_what_is_known() {
    let (state, _peer) = runtime(options()).await;
    let core = &state.core;
    let not_started = core.get_started_state();
    assert_eq!(state.adopt_session("other", setup()), not_started);
    *lock(&core.start_state) = AcpStartState::Started(started(ROOT));
    core.project(|updates| {
        updates.assistant_segment.next_segment_index = 3;
        None::<AcpParsedSessionEvent>
    });

    let adopted = state.adopt_session("other", setup()).unwrap();
    assert_eq!(adopted.session_id, "other");
    assert_eq!(adopted, current(&state));
    assert_eq!(lock(&core.model_config_id).as_deref(), Some("model"));
    assert_eq!(core.mode_state().unwrap().current_mode_id, "code");
    core.project(|updates| {
        assert_eq!(updates.assistant_segment.next_segment_index, 0);
        None::<AcpParsedSessionEvent>
    });

    let replay_idle = json!({ "_meta": { "t3SessionLoadReady": "replay_idle" } });
    state.adopt_session(ROOT, replay_idle.clone()).unwrap();
    assert_eq!(current(&state).session_setup_result, replay_idle);
    assert_eq!(json!(*core.config_options()), setup()["configOptions"]);
    assert_eq!(core.mode_state().unwrap().current_mode_id, "code");
    assert_eq!(lock(&core.model_config_id).as_deref(), Some("model"));

    state.adopt_session(ROOT, json!({})).unwrap();
    assert!(core.config_options().is_empty());
    assert_eq!(core.mode_state(), None);
    assert_eq!(*lock(&core.model_config_id), None);
    assert!(queued(core).is_empty());
}
