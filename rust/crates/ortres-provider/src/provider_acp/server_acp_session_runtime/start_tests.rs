#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(clippy::result_large_err)]

use std::future::ready;
use std::sync::Mutex;
use std::time::Duration;

use futures::FutureExt as _;
use pretty_assertions::assert_eq;

use super::*;
use crate::acp_client::tests::{Seen, seen, success, v2_agent};
use crate::acp_connection::tests::{Peer, within};
use crate::provider_acp::server_adapter::acp_session_runtime_options::AcpSessionRuntimeOptions;
use crate::provider_acp::server_adapter::acp_session_scope::AcpScope;
use crate::provider_acp::server_adapter::{AcpSessionRequestLogEvent, AcpSessionRequestStatus};
use crate::server_acp_session_runtime::connection::AcpRuntimeConnection;
use crate::server_acp_session_runtime::state::tests::{
    Logged, ROOT, config, logging_options, options, queued, runtime, tags,
};

enum Answer {
    Result(Value),
    Error(i64, &'static str),
    Never,
}

/// A v1 agent; `capabilities` are its `agentCapabilities`.
fn v1(capabilities: Value) -> Value {
    json!({ "protocolVersion": 1, "agentCapabilities": capabilities })
}

fn created() -> Answer {
    Answer::Result(json!({ "sessionId": ROOT }))
}

/// Runs `call` against an agent that answers with `answer`; gives the requests the agent got. One
/// that gets no answer is the last one the agent reads.
async fn against<T>(
    peer: &mut Peer,
    mut answer: impl FnMut(&Value) -> Answer,
    call: impl Future<Output = T>,
) -> (T, Vec<Value>) {
    let mut call = Box::pin(call);
    let mut sent = Vec::new();
    loop {
        let request = tokio::select! {
            biased;
            result = &mut call => return (result, sent),
            request = peer.recv() => request,
        };
        // Such as the cancel notification of an interrupted request.
        if request.get("id").is_none() {
            continue;
        }
        let reply = match answer(&request) {
            Answer::Result(result) => success(&request, result),
            Answer::Error(code, message) => json!({
                "jsonrpc": "2.0",
                "id": request["id"],
                "error": { "code": code, "message": message },
            }),
            Answer::Never => {
                sent.push(request);
                return (call.await, sent);
            }
        };
        peer.send(&reply);
        sent.push(request);
    }
}

fn methods(sent: &[Value]) -> Vec<&str> {
    sent.iter()
        .map(|request| request["method"].as_str().unwrap())
        .collect()
}

fn with_status(logged: &Logged, status: AcpSessionRequestStatus) -> Vec<AcpSessionRequestLogEvent> {
    let mut events = seen(logged);
    events.retain(|event| event.status == status);
    events
}

fn logged_methods(logged: &Logged, status: AcpSessionRequestStatus) -> Vec<String> {
    with_status(logged, status)
        .into_iter()
        .map(|event| event.method)
        .collect()
}

fn stdio(name: &str) -> Value {
    json!({ "type": "stdio", "name": name, "command": "/usr/bin/node", "args": [] })
}

// AcpJsonRpcConnection.test.ts:607
#[tokio::test]
async fn prefers_mcp_over_acp_when_the_agent_advertises_it() {
    let (logged, mut options) = logging_options();
    let acp = json!({ "type": "acp", "name": "t3-code", "serverId": "t3-code" });
    options.mcp_servers = Some(vec![stdio("t3-code")]);
    options.acp_mcp_servers = Some(vec![acp.clone()]);
    options.extra_roots = Some(vec!["/tmp/t3-tracked".to_owned()]);
    let (state, mut peer) = runtime(options).await;
    let mut agent = v2_agent();
    agent["capabilities"]["session"] = json!({ "mcp": { "acp": {} } });
    let answer = |request: &Value| match request["method"].as_str() {
        Some("initialize") => Answer::Result(agent.clone()),
        _ => created(),
    };
    let (started, _) = against(&mut peer, answer, state.start()).await;
    started.unwrap();
    let requests = with_status(&logged, AcpSessionRequestStatus::Started);
    let new = requests
        .iter()
        .find(|event| event.method == "session/new")
        .unwrap();
    assert_eq!(new.payload["mcpServers"], json!([acp]));
    assert_eq!(new.payload.get("additionalDirectories"), None);
}

#[tokio::test]
async fn mcp_servers_follow_the_transports_of_the_agent() {
    let mut options = options();
    options.mcp_servers = Some(vec![stdio("t3-code"), stdio("library")]);
    options.acp_mcp_servers = Some(vec![json!({ "type": "acp", "name": "t3-code" })]);
    options.http_mcp_servers = Some(vec![json!({ "type": "http", "name": "t3-code" })]);
    let (state, _peer) = runtime(options).await;
    let kinds = |transports: Value, activation: Option<&AcpSessionActivationOptions>| {
        let initialized = v1(json!({ "mcpCapabilities": transports }));
        state
            .session_mcp_servers(&initialized, activation)
            .iter()
            .map(|server| format!("{}:{}", server["type"], server["name"]).replace('"', ""))
            .collect::<Vec<_>>()
    };
    let both = json!({ "acp": true, "http": true });
    assert_eq!(kinds(both.clone(), None), ["acp:t3-code", "stdio:library"]);
    let http = ["http:t3-code", "stdio:library"];
    assert_eq!(kinds(json!({ "http": true }), None), http);
    let standard = ["stdio:t3-code", "stdio:library"];
    assert_eq!(kinds(json!({ "http": false }), None), standard);
    assert_eq!(kinds(Value::Null, None), standard);
    let no_acp = AcpSessionActivationOptions {
        acp_mcp_servers: Some(Vec::new()),
        ..AcpSessionActivationOptions::default()
    };
    assert_eq!(kinds(both.clone(), Some(&no_acp)), http);
    let other = AcpSessionActivationOptions {
        mcp_servers: Some(vec![stdio("other")]),
        ..AcpSessionActivationOptions::default()
    };
    assert_eq!(kinds(both, Some(&other)), ["acp:t3-code", "stdio:other"]);
}

#[tokio::test]
async fn setup_fields_hold_the_folders_and_the_meta() {
    let capable = v1(json!({ "sessionCapabilities": { "additionalDirectories": {} } }));
    let (state, _peer) = runtime(options()).await;
    assert!(state.session_setup_fields(&capable).is_empty());

    let mut options = options();
    options.additional_directories = Some(vec!["/shared".to_owned()]);
    options.extra_roots = Some(vec!["/tracked".to_owned()]);
    options.session_meta = Some(Arc::new(|initialized| {
        json!({ "protocol": initialized["protocolVersion"] })
            .as_object()
            .cloned()
    }));
    let (state, _peer) = runtime(options).await;
    assert_eq!(
        Value::Object(state.session_setup_fields(&capable)),
        json!({ "additionalDirectories": ["/shared", "/tracked"], "_meta": { "protocol": 1 } })
    );
    assert_eq!(
        state.session_setup_fields(&v1(json!({})))["additionalDirectories"],
        json!(["/shared"])
    );
}

fn requires_sign_in() -> impl FnMut(&Value) -> Answer {
    let mut agent = v2_agent();
    agent["authMethods"] =
        json!([{ "type": "agent", "methodId": "test", "name": "Mock agent authentication" }]);
    let mut signed_in = false;
    move |request| match request["method"].as_str() {
        Some("initialize") => Answer::Result(agent.clone()),
        Some("auth/login") => {
            assert_eq!(request["params"]["methodId"], "test");
            signed_in = true;
            Answer::Result(json!({}))
        }
        _ if signed_in => created(),
        _ => Answer::Error(-32000, "Authentication required"),
    }
}

// AcpJsonRpcConnection.test.ts:698
#[tokio::test]
async fn signs_in_when_asked_and_tries_the_session_again() {
    let (logged, mut options) = logging_options();
    options.auth_method_id = Some("test".to_owned());
    let (state, mut peer) = runtime(options).await;
    let (started, _) = against(&mut peer, requires_sign_in(), state.start()).await;
    assert_eq!(started.unwrap().session_id, ROOT);
    assert_eq!(
        logged_methods(&logged, AcpSessionRequestStatus::Started),
        ["initialize", "session/new", "authenticate", "session/new"]
    );
    assert_eq!(
        logged_methods(&logged, AcpSessionRequestStatus::Failed),
        ["session/new"]
    );
    assert_eq!(
        logged_methods(&logged, AcpSessionRequestStatus::Succeeded),
        ["initialize", "authenticate", "session/new"]
    );
}

// AcpJsonRpcConnection.test.ts:742
#[tokio::test]
async fn shows_that_a_sign_in_is_needed_without_doing_it() {
    let (logged, mut options) = logging_options();
    options.authenticate_on_auth_required = Some(false);
    options.auth_method_id = Some("test".to_owned());
    let initialized: Seen<Value> = Seen::default();
    options.on_initialized = Some({
        let initialized = Arc::clone(&initialized);
        Arc::new(move |result| {
            lock(&initialized).push(result);
            Box::pin(ready(()))
        })
    });
    let (state, mut peer) = runtime(options).await;
    let (started, _) = against(&mut peer, requires_sign_in(), state.start()).await;
    let error = started.unwrap_err();
    assert!(is_acp_authentication_required(&error));
    assert_eq!(
        seen(&initialized)[0]["authMethods"][0]["name"],
        "Mock agent authentication"
    );
    assert_eq!(
        logged_methods(&logged, AcpSessionRequestStatus::Started),
        ["initialize", "session/new"]
    );
}

// AcpSessionRuntime.authTimeout.test.ts:39
#[tokio::test(start_paused = true)]
async fn gives_up_on_a_sign_in_that_never_finishes() {
    for (startup_timeout, limit) in [
        (Some(Duration::from_millis(300)), "300ms"),
        (None, "1m 30s"),
    ] {
        let mut options = options();
        options.startup_timeout = startup_timeout;
        assert_eq!(
            give_up_on_sign_in(options).await,
            format!(
                "The agent asked to sign in (\"Login with Kilo\") and did not finish within {limit}. Run kilo auth login in the terminal, then try again."
            )
        );
    }
}

/// Why a start fails whose agent asks to sign in and never answers `authenticate`.
async fn give_up_on_sign_in(options: AcpSessionRuntimeOptions) -> String {
    let (state, mut peer) = runtime(options).await;
    let answer = |request: &Value| match request["method"].as_str() {
        Some("initialize") => {
            let mut agent = v1(json!({}));
            agent["authMethods"] = json!([{
                "id": "kilo-login",
                "name": "Login with Kilo",
                "description": "Run kilo auth login in the terminal",
            }]);
            Answer::Result(agent)
        }
        Some("session/new") => Answer::Error(-32000, "Authentication required"),
        _ => Answer::Never,
    };
    let (started, sent) = against(&mut peer, answer, state.start()).await;
    assert_eq!(
        methods(&sent),
        ["initialize", "session/new", "authenticate"]
    );
    started.unwrap_err().details.detail.clone().unwrap()
}

// AcpJsonRpcConnection.test.ts:784, without the prompt, which is not part of the start
#[tokio::test]
async fn starts_a_session_once() {
    let (state, mut peer) = runtime(options()).await;
    let answer = |request: &Value| match request["method"].as_str() {
        Some("initialize") => Answer::Result(v2_agent()),
        _ => created(),
    };
    let starts = async { tokio::join!(state.start(), state.start()) };
    let ((first, second), sent) = against(&mut peer, answer, starts).await;
    let started = first.unwrap();
    assert_eq!(second, Ok(started.clone()));
    assert_eq!(started.initialize_result["protocolVersion"], 2);
    assert_eq!(started.session_id, ROOT);
    assert_eq!(methods(&sent), ["initialize", "session/new"]);
    assert_eq!(within(state.start()).await, Ok(started));
}

// AcpJsonRpcConnection.test.ts:1631
#[tokio::test(start_paused = true)]
async fn an_agent_that_never_answers_initialize_fails_the_start() {
    let (state, mut peer) = runtime(options()).await;
    let (started, _) = against(&mut peer, |_| Answer::Never, state.start()).await;
    assert_eq!(
        started.unwrap_err().details.detail.as_deref(),
        Some("initialize timed out waiting for RPC response")
    );
    // It can be tried again.
    let answer = |request: &Value| match request["method"].as_str() {
        Some("initialize") => Answer::Result(v1(json!({}))),
        _ => created(),
    };
    let (started, _) = against(&mut peer, answer, state.start()).await;
    assert_eq!(started.unwrap().session_id, ROOT);
}

#[tokio::test(start_paused = true)]
async fn session_setup_has_the_startup_limit() {
    for (resumed, method) in [(None, "session/new"), (Some(ROOT), "session/resume")] {
        let mut options = options();
        options.resume_session_id = resumed.map(str::to_owned);
        let (state, mut peer) = runtime(options).await;
        let answer = |request: &Value| match request["method"].as_str() {
            Some("initialize") => {
                Answer::Result(v1(json!({ "sessionCapabilities": { "resume": {} } })))
            }
            _ => Answer::Never,
        };
        let (started, _) = against(&mut peer, answer, state.start()).await;
        assert_eq!(
            started.unwrap_err().details.detail,
            Some(format!("{method} timed out waiting for RPC response"))
        );
    }
}

#[tokio::test]
async fn initialize_says_what_the_client_can_do() {
    let mut given = options();
    given.client_capabilities = Some(json!({
        "fs": { "readTextFile": true },
        "session": { "configOptions": {} },
        "auth": { "terminal": false },
        "elicitation": { "form": {} },
        "_meta": { "x": 1 },
    }));
    let (state, _peer) = runtime(given).await;
    assert_eq!(
        state.core.initialize_client_capabilities().to_string(),
        json!({
            "fs": { "readTextFile": true, "writeTextFile": false },
            "terminal": false,
            "session": { "configOptions": {}, "notices": {}, "compaction": {} },
            "auth": { "terminal": false },
            "elicitation": { "form": {} },
            "_meta": { "x": 1 },
        })
        .to_string()
    );

    let (logged, mut options) = logging_options();
    options.initialize_meta = Some(json!({ "client": "test" }));
    let (state, mut peer) = runtime(options).await;
    let answer = |_: &Value| Answer::Result(v1(json!({})));
    let (initialized, _) = against(&mut peer, answer, state.initialize()).await;
    assert_eq!(initialized, Ok(v1(json!({}))));
    assert_eq!(
        seen(&logged)[0].payload,
        json!({
            "protocolVersion": 2,
            "clientCapabilities": {
                "fs": { "readTextFile": false, "writeTextFile": false },
                "terminal": false,
                "session": { "notices": {}, "compaction": {} },
            },
            "clientInfo": { "name": "t3-test", "version": "0.0.0" },
            "_meta": { "client": "test" },
        })
    );
}

fn resuming(method: Option<AcpResumeMethod>) -> AcpSessionRuntimeOptions {
    let mut options = options();
    options.cwd = "/work".to_owned();
    options.resume_session_id = Some("earlier".to_owned());
    options.resume_method = method;
    options
}

#[tokio::test]
async fn resumes_the_way_the_agent_can() {
    let load = json!({ "loadSession": true });
    let resume = json!({ "sessionCapabilities": { "resume": {} } });
    let both = json!({ "loadSession": true, "sessionCapabilities": { "resume": {} } });
    for (capabilities, method, expected) in [
        (&load, None, "session/load"),
        (&both, None, "session/load"),
        (&both, Some(AcpResumeMethod::Resume), "session/resume"),
        (&resume, None, "session/resume"),
    ] {
        let (state, mut peer) = runtime(resuming(method)).await;
        let answer = |request: &Value| match request["method"].as_str() {
            Some("initialize") => Answer::Result(v1(capabilities.clone())),
            _ => Answer::Result(json!({})),
        };
        let (started, sent) = against(&mut peer, answer, state.start()).await;
        assert_eq!(started.unwrap().session_id, "earlier");
        assert_eq!(methods(&sent), ["initialize", expected]);
        assert_eq!(
            sent[1]["params"],
            json!({ "sessionId": "earlier", "cwd": "/work", "mcpServers": [] })
        );
    }

    for (capabilities, method) in [(json!({}), None), (load, Some(AcpResumeMethod::Resume))] {
        let (state, mut peer) = runtime(resuming(method)).await;
        let answer = |_: &Value| Answer::Result(v1(capabilities.clone()));
        let (started, sent) = against(&mut peer, answer, state.start()).await;
        let error = started.unwrap_err();
        assert_eq!(error.code, -32601);
        assert_eq!(
            error.error_message,
            "ACP agent does not advertise session/load or session/resume support"
        );
        assert_eq!(methods(&sent), ["initialize"]);
    }
}

#[tokio::test(start_paused = true)]
async fn an_eager_sign_in_comes_first_and_may_take_long() {
    let mut options = options();
    options.authenticate_eagerly = Some(true);
    options.auth_method_id = Some("vertex".to_owned());
    let (state, mut peer) = runtime(options).await;
    let mut starting = Box::pin(state.start());
    let mut login = None;
    let answer = |request: &Value| match request["method"].as_str() {
        Some("initialize") => Answer::Result(v1(json!({}))),
        _ => {
            login = Some(request.clone());
            Answer::Never
        }
    };
    let hour = tokio::time::sleep(Duration::from_secs(3600));
    let waiting = async {
        tokio::select! {
            _ = &mut starting => panic!("the sign-in is still open"),
            () = hour => {}
        }
    };
    against(&mut peer, answer, waiting).await;
    let login = login.unwrap();
    assert_eq!(login["method"], "authenticate");
    assert_eq!(login["params"], json!({ "methodId": "vertex" }));
    peer.send(&success(&login, json!({})));
    let (started, sent) = against(&mut peer, |_| created(), starting).await;
    assert_eq!(started.unwrap().session_id, ROOT);
    assert_eq!(methods(&sent), ["session/new"]);
}

#[tokio::test]
async fn updates_that_come_during_the_start_are_replayed_after_it() {
    let (state, mut peer) = runtime(options()).await;
    let core = &state.core;
    let newer = config(ROOT, "code", "gpt-5.4");
    let setup = config(ROOT, "ask", "default")["update"]["configOptions"].clone();
    let (started, ()) = within(async {
        tokio::join!(state.start(), async {
            let request = peer.recv().await;
            peer.send(&success(&request, v1(json!({}))));
            let request = peer.recv().await;
            for params in [&config("child", "ask", "default"), &newer] {
                peer.send(&json!({
                    "jsonrpc": "2.0", "method": "session/update", "params": params,
                }));
            }
            let answer = json!({ "sessionId": ROOT, "configOptions": setup });
            peer.send(&success(&request, answer));
        })
    })
    .await;
    assert_eq!(
        started.unwrap().session_setup_result["configOptions"],
        setup
    );
    assert_eq!(
        json!(*core.config_options()),
        newer["update"]["configOptions"]
    );
    assert_eq!(core.mode_state().unwrap().current_mode_id, "code");
    assert_eq!(lock(&core.model_config_id).as_deref(), Some("model"));
    let events = queued(core);
    let published = tags(&events)
        .iter()
        .filter(|tag| **tag == "ConfigOptionsUpdated")
        .count();
    assert_eq!(published, 1);
}

#[tokio::test]
async fn sessions_of_one_process_initialize_it_once() {
    let (first, mut peer) = runtime(options()).await;
    let connection = AcpRuntimeConnection {
        initialize_state: Some(Arc::clone(&first.initialize_state)),
        ..first.connection.clone()
    };
    let core = AcpRuntimeCore::make(options());
    let second = AcpRuntimeState::make(core, connection, AcpScope::make()).await;
    let sessions = Mutex::new(0);
    let answer = |request: &Value| match request["method"].as_str() {
        Some("initialize") => Answer::Result(v1(json!({}))),
        _ => {
            let mut sessions = lock(&sessions);
            *sessions += 1;
            Answer::Result(json!({ "sessionId": format!("session-{sessions}") }))
        }
    };
    let starts = async { tokio::join!(first.start(), second.start()) };
    let ((one, two), sent) = against(&mut peer, answer, starts).await;
    assert_ne!(one.unwrap().session_id, two.unwrap().session_id);
    assert_eq!(methods(&sent), ["initialize", "session/new", "session/new"]);
}

#[tokio::test]
async fn another_caller_takes_over_an_interrupted_start() {
    let (state, mut peer) = runtime(options()).await;
    let mut first = Box::pin(state.start());
    tokio::select! {
        _ = &mut first => panic!("nobody answered"),
        _ = peer.recv() => {}
    }
    let mut second = Box::pin(state.start());
    assert!((&mut second).now_or_never().is_none());
    drop(first);
    let answer = |request: &Value| match request["method"].as_str() {
        Some("initialize") => Answer::Result(v1(json!({}))),
        _ => created(),
    };
    let (started, _) = against(&mut peer, answer, second).await;
    assert_eq!(started.unwrap().session_id, ROOT);
}

#[tokio::test]
async fn the_end_of_the_agent_fails_the_start_and_later_ones() {
    let (state, mut peer) = runtime(options()).await;
    let mut starting = Box::pin(state.start());
    tokio::select! {
        _ = &mut starting => panic!("nobody answered"),
        _ = peer.recv() => {}
    }
    peer.end_input();
    assert!(within(starting).await.is_err());
    within(async {
        while state.core.termination_error().is_none() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert_eq!(state.start().await.err(), state.core.termination_error());
}
