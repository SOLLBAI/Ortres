#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(clippy::result_large_err)]

use futures::StreamExt as _;
use ortres_shared::agent_scope::AgentScope;
use pretty_assertions::assert_eq;
use serde_json::json;

use super::*;
use crate::acp_connection::REQUEST_ID_START;
use crate::acp_connection::tests::within;
use crate::provider_acp::server_adapter::AcpClientInfo;
use crate::provider_acp::server_adapter::acp_runtime::AcpSharedProcessPool;
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::AcpSpawnInput;
use crate::server_acp_session_runtime::spawn::AcpNewSessionLauncher;

pub(crate) fn host() -> AcpProcessHost {
    AcpProcessHost {
        process_watch: None,
        platform: ortres_shared::host_process::platform().to_owned(),
        home_directory: "/home/agent-owner".to_owned(),
        // The supervisor that may run this test must not wrap the test's children.
        environment: std::env::vars()
            .filter(|(name, _)| name != "T3_RESOURCE_MONITOR_PATH")
            .collect(),
        new_session: AcpNewSessionLauncher {
            program: "setsid".to_owned(),
            args: Vec::new(),
        },
        agent_scope: Arc::new(AgentScope),
        linux_cgroup_controller: None,
        posix_process_tree_controller: None,
        windows_process_tree_terminator: None,
    }
}

/// An agent process that writes the next group of frames for each line it reads, with Node on
/// Windows and sh elsewhere. It ends after one line more, or with its stdin.
pub(crate) fn scripted_agent(replies: &[Vec<Value>]) -> AcpSpawnInput {
    let replies: Vec<String> = replies
        .iter()
        .map(|frames| frames.iter().map(|frame| format!("{frame}\n")).collect())
        .collect();
    let (command, flag, script) = if cfg!(windows) {
        let script = format!(
            "const replies = {}; require('readline').createInterface({{ input: process.stdin }}).on('line', () => {{ if (replies.length > 0) process.stdout.write(replies.shift()); else process.exit(19); }});",
            json!(replies)
        );
        ("node", "-e", script)
    } else {
        let answers: String = replies
            .iter()
            .map(|frames| format!("read -r line; printf '%s' '{frames}'; "))
            .collect();
        ("sh", "-c", format!("{answers}read -r line; exit 19"))
    };
    AcpSpawnInput {
        command: command.to_owned(),
        args: vec![flag.to_owned(), script],
        cwd: std::env::temp_dir().to_string_lossy().into_owned(),
        env: None,
        extend_env: None,
        shell: Some(false),
    }
}

/// The answer to the ACP request number `index` of a connection, counted from 0.
pub(crate) fn result(index: u64, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": REQUEST_ID_START + index, "result": result })
}

pub(crate) fn update(session_id: &str, update: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": "session/update",
        "params": { "sessionId": session_id, "update": update },
    })
}

fn options(replies: &[Vec<Value>]) -> AcpSessionRuntimeOptions {
    AcpSessionRuntimeOptions::new(
        scripted_agent(replies),
        AcpClientInfo {
            name: "t3-test".to_owned(),
            title: None,
            version: "0.0.0".to_owned(),
        },
    )
}

async fn runtime(options: AcpSessionRuntimeOptions) -> Result<AcpRuntimeRef, AcpError> {
    within(acp_session_runtime_layer(host())(options)).await
}

fn closed() -> AcpError {
    AcpError::transport("The ACP session runtime is closed.", "")
}

// AcpJsonRpcConnection.test.ts:784
#[tokio::test]
async fn starts_a_session_prompts_and_emits_normalized_events() {
    const SESSION: &str = "mock-session-1";
    let agent = json!({
        "protocolVersion": 2,
        "info": { "name": "mock-agent", "version": "0.0.0" },
        "capabilities": {},
    });
    let entry = |content: &str, status: &str| json!({ "content": content, "priority": "high", "status": status });
    let entries = [
        entry("Inspect mock ACP state", "completed"),
        entry("Implement the requested change", "in_progress"),
    ];
    let runtime = runtime(options(&[
        vec![result(0, agent)],
        vec![result(1, json!({ "sessionId": SESSION }))],
        vec![
            update(
                SESSION,
                json!({
                    "sessionUpdate": "plan_update",
                    "plan": { "type": "items", "planId": "mock-plan", "entries": entries },
                }),
            ),
            update(
                SESSION,
                json!({
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": "message-1",
                    "content": { "type": "text", "text": "hello from mock" },
                }),
            ),
            update(
                SESSION,
                json!({
                    "sessionUpdate": "state_update",
                    "state": "idle",
                    "stopReason": "end_turn",
                }),
            ),
            result(2, json!({})),
        ],
    ]))
    .await
    .unwrap();
    let started = within(runtime.start()).await.unwrap();
    assert_eq!(started.initialize_result["protocolVersion"], 2);
    assert_eq!(started.session_id, SESSION);

    let prompt = json!({ "prompt": [{ "type": "text", "text": "hi" }] });
    let answer = within(runtime.prompt(prompt, AcpPromptOptions::default())).await;
    assert_eq!(answer.unwrap()["stopReason"], "end_turn");
    let events: Vec<Value> = within(runtime.get_events().take(4).collect::<Vec<_>>())
        .await
        .into_iter()
        .map(|event| match event {
            AcpSessionRuntimeEvent::Parsed(event) => event.to_json(),
            _ => panic!("not an event of the prompt"),
        })
        .collect();
    let tags: Vec<_> = events.iter().map(|event| &event["_tag"]).collect();
    assert_eq!(
        tags,
        [
            "PlanUpdated",
            "AssistantItemStarted",
            "ContentDelta",
            "AssistantItemCompleted"
        ]
    );
    assert_eq!(events[0]["payload"]["nativePlanId"], "mock-plan");
    assert_eq!(events[0]["payload"]["kind"], "items");
    assert_eq!(events[0]["payload"]["plan"].as_array().unwrap().len(), 2);
    assert_eq!(events[1]["itemId"], events[2]["itemId"]);

    assert_eq!(runtime.shared_process_key(), None);
    assert!(runtime.terminate_process_group().is_none());
    within(runtime.dispose()).await;
    assert_eq!(within(runtime.start()).await, Err(closed()));
}

#[tokio::test]
async fn sends_a_request_of_the_caller_as_it_is() {
    let echoed = json!({ "echoed": true });
    let answer = json!({ "jsonrpc": "2.0", "id": 1, "result": echoed });
    let runtime = runtime(options(&[vec![answer]])).await.unwrap();
    let request = runtime.request("x/echo", json!({ "message": "hi" }));
    assert_eq!(within(request).await, Ok(echoed));
    within(runtime.dispose()).await;
    let request = runtime.request("x/echo", json!({}));
    assert_eq!(within(request).await, Err(closed()));
}

#[tokio::test]
async fn sessions_of_one_pool_share_a_process_and_leave_it_alone() {
    let pool = acp_shared_process_pools()(AcpSharedProcessPoolArgs {
        name: "acp:test".to_owned(),
        isolate_directories: false,
    });
    let mut options = options(&[
        vec![result(
            0,
            json!({ "protocolVersion": 1, "agentCapabilities": {} }),
        )],
        vec![result(1, json!({ "sessionId": "first" }))],
        vec![result(2, json!({ "sessionId": "second" }))],
        vec![json!({ "jsonrpc": "2.0", "id": 1, "result": {} })],
    ]);
    // macOS has no setsid program.
    options.own_detached_process_group = Some(!cfg!(target_os = "macos"));
    options.shared_processes = Some(Arc::clone(&pool));
    let first = runtime(options.clone()).await.unwrap();
    let second = runtime(options).await.unwrap();
    let key = first.shared_process_key().unwrap();
    assert_eq!(second.shared_process_key().as_ref(), Some(&key));
    assert!(first.terminate_process_group().is_none());
    assert_eq!(within(first.start()).await.unwrap().session_id, "first");
    assert_eq!(within(second.start()).await.unwrap().session_id, "second");

    within(first.dispose()).await;
    assert_eq!(within(first.start()).await, Err(closed()));
    let alive = second.request("x/ping", json!({}));
    assert_eq!(within(alive).await, Ok(json!({})));
    assert!(pool.can_join(&key, "/work"));
    within(second.dispose()).await;
    assert!(!pool.can_join(&key, "/work"));
}

#[tokio::test]
async fn a_pool_of_someone_else_is_an_error() {
    struct OtherPool;

    impl AcpSharedProcessPool for OtherPool {
        fn can_join(&self, _key: &str, _cwd: &str) -> bool {
            false
        }
    }

    let mut options = options(&[]);
    options.shared_processes = Some(Arc::new(OtherPool));
    let error = runtime(options).await.err().unwrap();
    assert_eq!(
        error.details.detail.as_deref(),
        Some("The shared process pool does not belong to the ACP session runtime.")
    );
}

#[tokio::test]
async fn an_agent_that_does_not_start_is_an_error() {
    let mut options = options(&[]);
    options.spawn.command = "ortres-test-no-such-agent".to_owned();
    let error = runtime(options).await.err().unwrap();
    assert_eq!(error.tag(), "AcpSpawnError");
}
