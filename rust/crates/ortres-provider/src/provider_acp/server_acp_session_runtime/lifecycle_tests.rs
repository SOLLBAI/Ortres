#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

use super::*;
use crate::acp_client::tests::{initialize, seen, success};
use crate::acp_connection::tests::{Peer, within};
use crate::provider_acp::server_adapter::AcpSessionRequestStatus;
use crate::provider_acp::server_adapter::acp_session_scope::lock;
use crate::server_acp_session_runtime::connection::{AcpInitializeState, AcpStartState};
use crate::server_acp_session_runtime::state::tests::{Logged, ROOT, logging_options, runtime};

/// A runtime that has initialized the scripted agent and, with `started`, opened its session.
async fn session(capabilities: Value, started: bool) -> (AcpRuntimeState, Peer, Logged) {
    let (logged, mut options) = logging_options();
    options.cwd = "/work".to_owned();
    options.additional_directories = Some(vec!["/tmp/t3-attachments".to_owned()]);
    options.extra_roots = Some(vec!["/tmp/t3-tracked".to_owned()]);
    options.session_meta = Some(std::sync::Arc::new(|initialized| {
        json!({ "negotiated": initialized["agentInfo"]["version"] })
            .as_object()
            .cloned()
    }));
    let (state, mut peer) = runtime(options).await;
    let answer = json!({
        "protocolVersion": 2,
        "info": { "name": "mock-agent", "version": "0.0.0" },
        "capabilities": capabilities,
        "authMethods": [{ "id": "test", "methodId": "test", "name": "Test", "type": "agent" }],
    });
    let initialize_result = initialize(state.connection.acp.agent(), &mut peer, answer).await;
    *lock(&state.initialize_state) = AcpInitializeState::Started(initialize_result.clone());
    if started {
        *lock(&state.core.start_state) = AcpStartState::Started(AcpSessionRuntimeStartResult {
            session_id: ROOT.to_owned(),
            initialize_result,
            session_setup_result: json!({}),
        });
    }
    (state, peer, logged)
}

fn all_capabilities() -> Value {
    json!({
        "session": { "delete": {}, "fork": {}, "additionalDirectories": {} },
        "providers": {},
    })
}

/// Answers the one request that `call` sends, which must have `method`, and returns its params.
async fn answered<T>(
    peer: &mut Peer,
    method: &str,
    answer: Value,
    call: impl Future<Output = Result<T, AcpError>>,
) -> (Result<T, AcpError>, Value) {
    tokio::join!(within(call), async {
        let request = peer.recv().await;
        assert_eq!(request["method"], method);
        if answer.get("code").is_some() {
            peer.send(&json!({ "jsonrpc": "2.0", "id": request["id"], "error": answer }));
        } else {
            peer.send(&success(&request, answer));
        }
        request["params"].clone()
    })
}

fn current_session(state: &AcpRuntimeState) -> String {
    state.core.get_started_state().unwrap().session_id
}

// AcpJsonRpcConnection.test.ts:646
#[tokio::test]
async fn supports_session_deletion_and_secret_safe_provider_management() {
    // None of these needs a started session.
    let (state, mut peer, logged) = session(all_capabilities(), false).await;
    let call = state.delete_session("native-session-1");
    let (deleted, params) = answered(&mut peer, "session/delete", json!({}), call).await;
    deleted.unwrap();
    assert_eq!(params["sessionId"], "native-session-1");
    let providers = json!({
        "providers": [{
            "providerId": "mock-provider",
            "supported": ["openai", "anthropic"],
            "required": false,
            "current": null,
        }],
    });
    let call = state.list_providers();
    let (listed, _) = answered(&mut peer, "providers/list", providers.clone(), call).await;
    assert_eq!(listed.unwrap()["providers"][0]["current"], Value::Null);
    let headers = json!({ "Authorization": "Bearer top-secret" });
    let provider = SetProviderRequest {
        provider_id: "mock-provider".to_owned(),
        api_type: "openai".to_owned(),
        base_url: "https://api.example.test/v1".to_owned(),
        headers: Some(headers.clone()),
    };
    let call = state.set_provider(provider.clone());
    let (set, params) = answered(&mut peer, "providers/set", json!({}), call).await;
    set.unwrap();
    assert_eq!(params["headers"], headers);
    let refusal = json!({ "code": -32603, "message": "Refused" });
    let call = state.set_provider(provider);
    let (refused, _) = answered(&mut peer, "providers/set", refusal, call).await;
    assert!(!format!("{:?}", refused.unwrap_err()).contains("top-secret"));
    let call = state.disable_provider("mock-provider");
    let (disabled, params) = answered(&mut peer, "providers/disable", json!({}), call).await;
    disabled.unwrap();
    assert_eq!(params["providerId"], "mock-provider");

    let logged = seen(&logged);
    let set = logged
        .iter()
        .find(|event| event.method == "providers/set")
        .unwrap();
    assert_eq!(
        set.payload,
        json!({
            "providerId": "mock-provider",
            "apiType": "openai",
            "baseUrl": "https://api.example.test/v1",
            "headers": { "Authorization": "[redacted]" },
        })
    );
    assert!(!format!("{logged:?}").contains("top-secret"));
}

// AcpJsonRpcConnection.test.ts:1076; session/new and the prompt on the fork are tasks 22 and 21
#[tokio::test]
async fn supports_session_list_fork_resume_and_close() {
    let (state, mut peer, logged) = session(all_capabilities(), true).await;
    let none = &AcpSessionActivationOptions::default();
    let sessions = json!({ "sessions": [{ "sessionId": ROOT, "cwd": "/work" }] });
    let call = state.list_sessions(None);
    let (listed, params) = answered(&mut peer, "session/list", sessions.clone(), call).await;
    assert_eq!(listed.unwrap()["sessions"][0]["sessionId"], ROOT);
    assert_eq!(params["cwd"], "/work");
    let call = state.list_sessions(Some("page-2"));
    let (_, params) = answered(&mut peer, "session/list", sessions, call).await;
    assert_eq!(params["cursor"], "page-2");

    let fork = json!({ "sessionId": "mock-session-1-fork", "configOptions": [] });
    let call = state.fork_session(ROOT, none, None);
    let (forked, _) = answered(&mut peer, "session/fork", fork, call).await;
    assert_eq!(forked.unwrap().session_id, "mock-session-1-fork");
    assert_eq!(current_session(&state), "mock-session-1-fork");
    let resume = json!({ "configOptions": [] });
    let call = state.resume_session(ROOT, none);
    let (resumed, _) = answered(&mut peer, "session/resume", resume, call).await;
    assert_eq!(resumed.unwrap().session_id, ROOT);
    assert_eq!(current_session(&state), ROOT);
    let call = state.close_session(None);
    let (closed, params) = answered(&mut peer, "session/close", json!({}), call).await;
    closed.unwrap();
    assert_eq!(params["sessionId"], ROOT);
    let call = state.close_session(Some("other"));
    let (_, params) = answered(&mut peer, "session/close", json!({}), call).await;
    assert_eq!(params["sessionId"], "other");
    let (left, _) = answered(&mut peer, "auth/logout", json!({}), state.logout()).await;
    left.unwrap();

    let started: Vec<_> = seen(&logged)
        .into_iter()
        .filter(|event| event.status == AcpSessionRequestStatus::Started)
        .collect();
    let methods: Vec<_> = started.iter().map(|event| event.method.as_str()).collect();
    assert_eq!(
        methods,
        [
            "session/list",
            "session/list",
            "session/fork",
            "session/resume",
            "session/close",
            "session/close",
            "logout"
        ]
    );
    // Omitted roots clear an agent's stored ones, so every activation resends them.
    for event in &started[2..4] {
        assert_eq!(
            event.payload,
            json!({
                "sessionId": ROOT,
                "cwd": "/work",
                "additionalDirectories": ["/tmp/t3-attachments", "/tmp/t3-tracked"],
                "_meta": { "negotiated": "0.0.0" },
                "mcpServers": [],
            })
        );
    }
}

// AcpJsonRpcConnection.test.ts:1156
#[tokio::test]
async fn a_refused_lifecycle_request_fails_and_the_old_session_goes_on() {
    let (state, mut peer, _) = session(all_capabilities(), true).await;
    let none = &AcpSessionActivationOptions::default();
    let refusal = || json!({ "code": -32000, "message": "Authentication required" });
    let call = state.list_sessions(None);
    let (listed, _) = answered(&mut peer, "session/list", refusal(), call).await;
    let call = state.fork_session(ROOT, none, None);
    let (forked, _) = answered(&mut peer, "session/fork", refusal(), call).await;
    let call = state.resume_session("other", none);
    let (resumed, _) = answered(&mut peer, "session/resume", refusal(), call).await;
    // A v2 agent loads with `session/resume`.
    let call = state.load_session("other", none);
    let (loaded, _) = answered(&mut peer, "session/resume", refusal(), call).await;
    let call = state.close_session(None);
    let (closed, _) = answered(&mut peer, "session/close", refusal(), call).await;
    for error in [
        listed.unwrap_err(),
        forked.unwrap_err(),
        resumed.unwrap_err(),
        loaded.unwrap_err(),
        closed.unwrap_err(),
    ] {
        assert_eq!((error.tag(), error.code), ("AcpRequestError", -32000));
    }
    assert_eq!(current_session(&state), ROOT);
}

#[tokio::test]
async fn a_loaded_session_becomes_the_current_one() {
    let (state, mut peer, _) = session(all_capabilities(), true).await;
    let none = &AcpSessionActivationOptions::default();
    let call = state.load_session("other", none);
    let answer = json!({ "configOptions": [] });
    let (loaded, params) = answered(&mut peer, "session/resume", answer, call).await;
    assert_eq!(loaded.unwrap().session_id, "other");
    assert_eq!(params["sessionId"], "other");
    assert_eq!(current_session(&state), "other");
}

#[tokio::test]
async fn the_meta_of_a_fork_replaces_the_session_meta() {
    let (state, mut peer, logged) = session(all_capabilities(), true).await;
    let meta = json!({ "fork": true });
    let none = &AcpSessionActivationOptions::default();
    let call = state.fork_session(ROOT, none, Some(meta));
    let fork = json!({ "sessionId": "fork", "configOptions": [] });
    let (forked, _) = answered(&mut peer, "session/fork", fork, call).await;
    forked.unwrap();
    assert_eq!(seen(&logged)[0].payload["_meta"], json!({ "fork": true }));
}

#[tokio::test]
async fn a_method_the_agent_does_not_advertise_is_not_sent() {
    let (state, _peer, logged) = session(json!({}), false).await;
    let mut initialized = json!({ "protocolVersion": 2, "agentCapabilities": {} });
    let provider = SetProviderRequest {
        provider_id: String::new(),
        api_type: String::new(),
        base_url: String::new(),
        headers: None,
    };
    // An agent without any capabilities at all is no different.
    for _ in 0..2 {
        *lock(&state.initialize_state) = AcpInitializeState::Started(initialized.clone());
        let providers = "ACP agent does not advertise provider configuration support";
        for (result, text) in [
            (
                state.list_sessions(None).await,
                "ACP agent does not advertise session/list support",
            ),
            (
                state.delete_session("one").await,
                "ACP agent does not advertise session/delete support",
            ),
            (state.list_providers().await, providers),
            (state.set_provider(provider.clone()).await, providers),
            (state.disable_provider("one").await, providers),
            (
                state.logout().await,
                "ACP agent does not advertise logout support",
            ),
        ] {
            let error = result.unwrap_err();
            assert_eq!((error.tag(), error.code), ("AcpRequestError", -32601));
            assert_eq!(error.error_message, text);
        }
        initialized = json!({ "protocolVersion": 2 });
    }
    assert!(seen(&logged).is_empty());
}
