//! Start, sign-in and session methods: `AcpJsonRpcConnection.test.ts` and
//! `AcpSessionRuntime.authTimeout.test.ts`. Line 596 is in `startup_auth.rs`.

use pretty_assertions::assert_eq;

use super::*;
use crate::provider_acp::server_adapter::acp_runtime::AcpSessionActivationOptions;
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::SetProviderRequest;

const SESSION: &str = "mock-session-1";

fn signs_in_to_mock(agents: &Agents) -> AcpSessionRuntimeOptions {
    agents.options(&[
        ("T3_ACP_AUTH_METHOD_ID", "test"),
        ("T3_ACP_REQUIRE_AUTH", "1"),
    ])
}

// AcpJsonRpcConnection.test.ts:510
#[tokio::test]
async fn drains_large_stderr_output_and_keeps_auth_sized_logging_chunks() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let lengths = Arc::new(Mutex::new(Vec::new()));
    for log_stderr in [false, true] {
        let mut options = agents.options(&[("T3_ACP_FLOOD_STDERR", "1")]);
        if log_stderr {
            let lengths = Arc::clone(&lengths);
            options.on_stderr = Some(Arc::new(move |text| {
                locked(&lengths).push(text.encode_utf16().count());
                ready(Ok(())).boxed()
            }));
        }
        let runtime = agents.make(options).await;
        let initialized = within(runtime.initialize()).await.unwrap();
        assert_eq!(initialized["protocolVersion"], 2);
        agents.close(&runtime).await;
    }
    let longest = locked(&lengths).iter().copied().max().unwrap();
    assert!((16_384..=32_768).contains(&longest), "{longest}");
}

// AcpJsonRpcConnection.test.ts:536
#[tokio::test]
async fn releases_a_queued_event_drain_when_its_runtime_scope_closes() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let runtime = agents.started(&[]).await;
    let mut events = runtime.get_events();
    let barrier = AcpDeferred::<()>::new();
    let received = barrier.clone();
    let reader = tokio::spawn(async move {
        while let Some(event) = events.next().await {
            if let AcpSessionRuntimeEvent::EventStreamBarrier { acknowledge } = event {
                received.succeed(());
                std::future::pending::<()>().await;
                drop(acknowledge);
            }
        }
    });
    let drain = tokio::spawn(runtime.drain_events());
    within(barrier.wait()).await;
    assert!(!drain.is_finished());
    agents.close(&runtime).await;
    within(drain).await.unwrap();
    within(runtime.drain_events()).await;
    reader.abort();
    let error = within(runtime.initialize()).await.unwrap_err();
    assert_eq!(error.tag(), "AcpTransportError");
    assert_eq!(
        error.details.detail.as_deref(),
        Some("The ACP session runtime is closed.")
    );
}

// AcpJsonRpcConnection.test.ts:569, both cases
#[tokio::test]
async fn does_not_restore_ambient_variables_to_a_sanitized_child_environment() {
    let Some(mut agents) = Agents::mock().await else {
        return;
    };
    agents
        .host
        .environment
        .insert("T3_ACP_RUNTIME_AMBIENT".to_owned(), "sentinel".to_owned());
    for extend_env in [Some(false), None] {
        let mut options = agents.options(&[("T3_ACP_RUNTIME_EXPLICIT", "kept")]);
        options.spawn.extend_env = extend_env;
        let runtime = agents.make(options).await;
        within(runtime.initialize()).await.unwrap();
        assert_eq!(
            within(runtime.request("_test/environment", json!({}))).await,
            Ok(json!({ "inherited": false, "explicit": true }))
        );
        agents.close(&runtime).await;
    }
}

// AcpJsonRpcConnection.test.ts:607
#[tokio::test]
async fn prefers_mcp_over_acp_only_when_the_agent_advertises_that_transport() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let mut options = agents.options(&[("T3_ACP_MCP_ACP", "1")]);
    options.mcp_servers = Some(vec![
        json!({ "type": "stdio", "name": "t3-code", "command": "/usr/bin/node", "args": [] }),
    ]);
    let over_acp = json!({ "type": "acp", "name": "t3-code", "serverId": "t3-code" });
    options.acp_mcp_servers = Some(vec![over_acp.clone()]);
    options.extra_roots = Some(vec!["/tmp/t3-tracked".to_owned()]);
    let requests = Requests::of(&mut options);
    let runtime = agents.make(options).await;
    within(runtime.start()).await.unwrap();
    let created = requests.payload("session/new");
    assert_eq!(created["mcpServers"], json!([over_acp]));
    // This agent does not advertise additional directories, so the thread's other folders stay out.
    assert_eq!(created.get("additionalDirectories"), None);
    agents.close(&runtime).await;
}

// AcpJsonRpcConnection.test.ts:646
#[tokio::test]
async fn supports_v2_session_deletion_and_secret_safe_provider_management() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let mut options = agents.options(&[("T3_ACP_V2_MANAGEMENT", "1")]);
    let requests = Requests::of(&mut options);
    let runtime = agents.make(options).await;
    within(runtime.start()).await.unwrap();
    let state = runtime.state();
    let provider =
        || async { within(state.list_providers()).await.unwrap()["providers"][0].take() };

    within(state.delete_session("native-session-1"))
        .await
        .unwrap();
    let listed = provider().await;
    assert_eq!(listed["providerId"], "mock-provider");
    assert_eq!(listed.get("current"), Some(&Value::Null));
    let set = SetProviderRequest {
        provider_id: "mock-provider".to_owned(),
        api_type: "openai".to_owned(),
        base_url: "https://api.example.test/v1".to_owned(),
        headers: Some(json!({ "Authorization": "Bearer top-secret" })),
    };
    within(state.set_provider(set)).await.unwrap();
    assert_eq!(
        provider().await["current"],
        json!({ "apiType": "openai", "baseUrl": "https://api.example.test/v1" })
    );
    within(state.disable_provider("mock-provider"))
        .await
        .unwrap();
    assert_eq!(provider().await.get("current"), Some(&Value::Null));

    assert_eq!(
        requests.payload("providers/set")["headers"],
        json!({ "Authorization": "[redacted]" })
    );
    for event in locked(&requests.0).iter() {
        let logged = format!("{} {:?} {:?}", event.payload, event.result, event.cause);
        assert!(!logged.contains("top-secret"), "{}", event.method);
    }
    agents.close(&runtime).await;
}

// AcpJsonRpcConnection.test.ts:698
#[tokio::test]
async fn authenticates_explicitly_typed_v2_agent_methods_and_retries_session_creation() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let mut options = signs_in_to_mock(&agents);
    let requests = Requests::of(&mut options);
    let runtime = agents.make(options).await;
    let started = within(runtime.start()).await.unwrap();
    assert_eq!(started.session_id, SESSION);
    assert_eq!(
        requests.started(),
        ["initialize", "session/new", "authenticate", "session/new"]
    );
    assert_eq!(
        requests.methods(AcpSessionRequestStatus::Failed),
        ["session/new"]
    );
    assert_eq!(
        requests.methods(AcpSessionRequestStatus::Succeeded),
        ["initialize", "authenticate", "session/new"]
    );
    agents.close(&runtime).await;
}

// AcpJsonRpcConnection.test.ts:742
#[tokio::test]
async fn can_surface_auth_required_without_authenticating_during_discovery() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let mut options = signs_in_to_mock(&agents);
    options.authenticate_on_auth_required = Some(false);
    let advertised = Arc::new(Mutex::new(Value::Null));
    options.on_initialized = Some({
        let advertised = Arc::clone(&advertised);
        Arc::new(move |initialized: Value| {
            *locked(&advertised) = initialized["authMethods"][0]["name"].clone();
            ready(()).boxed()
        })
    });
    let requests = Requests::of(&mut options);
    let runtime = agents.make(options).await;
    assert!(within(runtime.start()).await.is_err());
    assert_eq!(*locked(&advertised), "Mock agent authentication");
    assert_eq!(requests.started(), ["initialize", "session/new"]);
    agents.close(&runtime).await;
}

// AcpJsonRpcConnection.test.ts:1076
#[tokio::test]
async fn supports_negotiated_acp_session_list_fork_resume_and_close_methods() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let mut options = agents.options(&[("T3_ACP_SESSION_LIFECYCLE", "1")]);
    options.additional_directories = Some(vec!["/tmp/t3-attachments".to_owned()]);
    options.extra_roots = Some(vec!["/tmp/t3-tracked".to_owned()]);
    options.session_meta = Some(Arc::new(|initialized| {
        let version = initialized["agentInfo"]["version"]
            .as_str()
            .unwrap_or("none");
        json!({ "negotiated": version }).as_object().cloned()
    }));
    let requests = Requests::of(&mut options);
    let runtime = agents.make(options).await;
    let started = within(runtime.start()).await.unwrap();
    let capabilities = &started.initialize_result["agentCapabilities"];
    for method in ["list", "fork", "resume", "close"] {
        let capability = &capabilities["sessionCapabilities"][method];
        assert!(capability.is_object(), "{method}: {capability}");
    }
    assert!(capabilities["auth"]["logout"].is_object());

    let state = runtime.state();
    let listed = within(state.list_sessions(None)).await.unwrap();
    let sessions = listed["sessions"].as_array().unwrap();
    let ids: Vec<_> = sessions
        .iter()
        .map(|session| &session["sessionId"])
        .collect();
    assert_eq!(ids, [SESSION]);

    let options = AcpSessionActivationOptions::default;
    let forked = within(runtime.fork_session(SESSION, options(), None))
        .await
        .unwrap();
    assert_eq!(forked.session_id, "mock-session-1-fork");
    prompt(&runtime, "on fork").await.unwrap();
    let resumed = within(runtime.resume_session(SESSION, options()))
        .await
        .unwrap();
    assert_eq!(resumed.session_id, SESSION);
    within(runtime.close_session()).await.unwrap();
    within(state.logout()).await.unwrap();

    assert_eq!(
        requests.payload("session/prompt")["sessionId"],
        "mock-session-1-fork"
    );
    let sent = requests.started();
    for method in [
        "session/list",
        "session/fork",
        "session/resume",
        "session/close",
        "logout",
    ] {
        assert!(sent.iter().any(|sent| sent == method), "{method}");
    }
    // Omitted roots clear an agent's stored ones, so every activation resends them.
    for method in ["session/new", "session/fork", "session/resume"] {
        let payload = requests.payload(method);
        assert_eq!(
            payload["additionalDirectories"],
            json!(["/tmp/t3-attachments", "/tmp/t3-tracked"]),
            "{method}"
        );
        assert_eq!(payload["_meta"]["negotiated"], "0.0.0", "{method}");
    }
    agents.close(&runtime).await;
}

// AcpJsonRpcConnection.test.ts:1156
#[tokio::test]
async fn rejects_unauthenticated_acp_session_lifecycle_requests() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let mut options = agents.options(&[
        ("T3_ACP_REQUIRE_AUTH", "1"),
        ("T3_ACP_SESSION_LIFECYCLE", "1"),
    ]);
    options.auth_method_id = None;
    options.resume_session_id = Some(SESSION.to_owned());
    let runtime = agents.make(options).await;
    within(runtime.start()).await.unwrap();
    let options = AcpSessionActivationOptions::default;
    let refused = [
        within(runtime.state().list_sessions(None)).await.err(),
        within(runtime.fork_session(SESSION, options(), None))
            .await
            .err(),
        within(runtime.resume_session(SESSION, options()))
            .await
            .err(),
        within(runtime.close_session()).await.err(),
    ];
    for error in refused {
        let error = error.unwrap();
        assert_eq!((error.tag(), error.code), ("AcpRequestError", -32000));
    }
    agents.close(&runtime).await;
}

// AcpJsonRpcConnection.test.ts:1206
#[tokio::test]
async fn fails_session_startup_when_session_load_returns_an_error() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let mut options = agents.options(&[("T3_ACP_FAIL_LOAD_SESSION", "1")]);
    options.resume_session_id = Some("stale-session-id".to_owned());
    let runtime = agents.make(options).await;
    let error = within(runtime.start()).await.unwrap_err();
    assert_eq!(error.tag(), "AcpRequestError");
    agents.close(&runtime).await;
}

/// An agent that is not signed in, like Kilo without `kilo auth login`: session/new asks to sign
/// in, and authenticate never answers because the login waits in a terminal no one sees.
const SIGNED_OUT_AGENT: &str = r#"
const send = (message) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\n");
let buffer = "";
process.stdin.on("data", (data) => {
  buffer += data;
  let index;
  while ((index = buffer.indexOf("\n")) >= 0) {
    const line = buffer.slice(0, index);
    buffer = buffer.slice(index + 1);
    if (!line.trim()) continue;
    const { id, method } = JSON.parse(line);
    if (method === "initialize") {
      send({ id, result: { protocolVersion: 1, agentCapabilities: {}, authMethods: [
        { id: "kilo-login", name: "Login with Kilo", description: "Run kilo auth login in the terminal" },
      ] } });
    } else if (method === "session/new") {
      send({ id, error: { code: -32000, message: "Authentication required" } });
    } else if (method === "authenticate") {
      // Never answers.
    } else if (id !== undefined) {
      send({ id, error: { code: -32601, message: "Method not found" } });
    }
  }
});
"#;

// AcpSessionRuntime.authTimeout.test.ts:39. TypeScript allows 300 ms, but the limit also holds for
// initialize, and a busy machine may need longer to start Node.
#[tokio::test]
async fn gives_up_on_a_sign_in_that_never_finishes_and_says_how_to_sign_in() {
    let Some(agents) = Agents::scripted(SIGNED_OUT_AGENT).await else {
        return;
    };
    let mut options = agents.options(&[]);
    options.auth_method_id = None;
    options.startup_timeout = Some(Duration::from_secs(5));
    let runtime = agents.make(options).await;
    let error = within(runtime.start()).await.unwrap_err();
    let text = format!("{error:?}");
    assert!(text.contains("did not finish within"), "{text}");
    assert!(text.contains("kilo auth login"), "{text}");
    agents.close(&runtime).await;
}
