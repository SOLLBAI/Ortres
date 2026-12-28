//! Forking, stopping, replacing and closing a session, and what the agent may ask of the client.

use pretty_assertions::assert_eq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::background::{continues, turn_id};
use super::*;
use crate::provider_acp::server_adapter::acp_negotiated_flag::AcpAdapterV2ClientTerminals;
use crate::provider_acp::server_adapter::{
    AcpBackgroundTaskMutation, AcpBackgroundTaskStatus, AcpCallback,
};
use crate::provider_core::server_provider_adapter::ProviderAdapterV2ForkThreadInput;
use crate::server_acp_session_router::AcpRequestContext;

impl Open {
    /// The agent's request to the newest runtime, before its answer is awaited.
    fn ask(
        &self,
        handler: &'static str,
        params: Value,
    ) -> impl Future<Output = Result<Value, AcpError>> + Send + 'static {
        let native = self.agents.native(self.agents.count() - 1);
        let handler = lock(&native.request_handlers)
            .get(handler)
            .cloned()
            .expect("the runtime registers the handler");
        let context = AcpRequestContext {
            request_id: "request".to_owned(),
            method: "test".to_owned(),
        };
        handler(params, context)
    }

    /// The lines of the environment a terminal of `session_id` gets, for the variables asserted.
    async fn terminal_environment(&self, session_id: &str) -> Vec<String> {
        let (command, args) = if cfg!(windows) {
            ("cmd.exe", json!(["/d", "/c", "set"]))
        } else {
            ("env", json!([]))
        };
        let create = json!({
            "sessionId": session_id,
            "command": command,
            "args": args,
            "cwd": std::env::temp_dir(),
        });
        let created = soon(self.ask("handle_create_terminal", create))
            .await
            .unwrap();
        let terminal = json!({ "sessionId": session_id, "terminalId": created["terminalId"] });
        soon(self.ask("handle_terminal_wait_for_exit", terminal.clone()))
            .await
            .unwrap();
        let output = soon(self.ask("handle_terminal_output", terminal))
            .await
            .unwrap();
        let mut lines: Vec<_> = output["output"]
            .as_str()
            .unwrap()
            .lines()
            .filter(|line| {
                line.starts_with("ORTRES_THREAD_ID=")
                    || line.starts_with("T3_ACP_MCP_AUTHORIZATION=")
            })
            .map(str::to_owned)
            .collect();
        lines.sort();
        lines
    }
}

// 6571
#[tokio::test]
async fn negotiates_and_runs_a_native_fork_with_the_credentials_of_its_thread() {
    let harness = adapter_with(
        |_| {},
        |native, _| {
            let mut start = started("mock-session-1");
            start.initialize_result["agentCapabilities"]["sessionCapabilities"]["fork"] = json!({});
            start.session_setup_result = json!({
                "configOptions": [{
                    "id": "model",
                    "name": "Model",
                    "category": "model",
                    "type": "select",
                    "currentValue": "default",
                    "options": [{ "value": "default", "name": "Auto" }],
                }],
            });
            native.calls.queue::<Started>("start", Ok(start));
            native
                .calls
                .queue::<Started>("fork_session", Ok(started("mock-session-1-fork")));
        },
        |options| options.client_terminals = Some(AcpAdapterV2ClientTerminals::default()),
    )
    .await;
    let endpoint = "http://127.0.0.1:43123/mcp";
    for (thread, token) in [
        ("thread", "Bearer source-thread-token"),
        ("fork-target", "Bearer target-thread-token"),
    ] {
        harness
            .mcp_sessions
            .set(mcp_session(thread, endpoint, token));
    }
    let open = harness.open(None).await;
    let capabilities = open.runtime.provider_session()["capabilities"].clone();
    assert_eq!(capabilities["threads"]["canForkThread"], true);
    assert_eq!(capabilities["threads"]["canReadThreadSnapshot"], true);
    assert_eq!(
        capabilities["sessions"]["supportsModelSwitchInSession"],
        true
    );
    assert_eq!(
        capabilities["sessions"]["supportsRuntimeModeSwitchInSession"],
        false
    );

    let input: ProviderAdapterV2ForkThreadInput = serde_json::from_value(json!({
        "sourceProviderThread": open.thread,
        "targetThreadId": "fork-target",
    }))
    .unwrap();
    let forked = soon(open.runtime.fork_thread(input)).await.unwrap();
    assert_eq!(native_id(&open.thread), "mock-session-1");
    assert_eq!(native_id(&forked), "mock-session-1-fork");
    assert_eq!(forked["appThreadId"], "fork-target");
    assert_eq!(forked["forkedFrom"]["providerThreadId"], open.thread["id"]);
    let requests: Vec<Value> = lock(&open.agents.natives)
        .iter()
        .flat_map(|native| lock(&native.sent).clone())
        .filter(|(name, _)| *name == "fork_session")
        .map(|(_, request)| request)
        .collect();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["sessionId"], "mock-session-1");
    let servers = requests[0]["mcpServers"].as_array().unwrap();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0]["name"], "t3-code");
    let environment = servers[0]["env"].as_array().unwrap();
    for (name, value) in [
        ("T3_ACP_MCP_ENDPOINT", endpoint),
        ("T3_ACP_MCP_AUTHORIZATION", "Bearer target-thread-token"),
    ] {
        assert!(environment.contains(&json!({ "name": name, "value": value })));
    }

    soon(open.runtime.ensure_thread(ensure(None, false)))
        .await
        .unwrap();
    let unknown = open
        .terminal_environment("mock-child-session-without-credential-scope")
        .await;
    assert!(
        !unknown
            .iter()
            .any(|line| line.starts_with("T3_ACP_MCP_AUTHORIZATION=")),
        "{unknown:?}"
    );
    assert_eq!(
        open.terminal_environment("mock-session-1-fork").await,
        [
            "ORTRES_THREAD_ID=fork-target",
            "T3_ACP_MCP_AUTHORIZATION=Bearer target-thread-token",
        ]
    );
}

// 6769
#[tokio::test]
async fn offers_no_client_files_or_terminals_when_the_flavor_does_not_opt_in() {
    let harness = adapter(|_| {}, |_, _| {}).await;
    let mut open = harness.open(None).await;
    open.start(1).await;
    assert_eq!(open.terminal().await["status"], "completed");
    let capabilities = lock(&open.agents.inputs)[0]
        .client_capabilities
        .clone()
        .unwrap();
    assert_eq!(
        (&capabilities["fs"], &capabilities["terminal"]),
        (
            &json!({ "readTextFile": false, "writeTextFile": false }),
            &json!(false)
        )
    );
    // The transport answers a request without a handler with method-not-found.
    let native = open.agents.native(0);
    let handlers = lock(&native.request_handlers);
    for handler in [
        "handle_read_text_file",
        "handle_write_text_file",
        "handle_create_terminal",
    ] {
        assert!(!handlers.contains_key(handler), "{handler}");
    }
}

// 6987
#[tokio::test]
async fn stop_closes_an_mcp_over_acp_call_stalled_on_its_sse_response() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/mcp", listener.local_addr().unwrap());
    let (responding, closed) = (AcpDeferred::new(), AcpDeferred::new());
    let (stalls, ends) = (responding.clone(), closed.clone());
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0; 8192];
        assert!(stream.read(&mut request).await.unwrap() > 0);
        let event = "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\n\n";
        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n";
        stream
            .write_all(format!("{head}{event}").as_bytes())
            .await
            .unwrap();
        stalls.succeed(());
        while !matches!(stream.read(&mut request).await, Ok(0) | Err(_)) {}
        ends.succeed(());
    });
    let prompt_ends = AcpDeferred::new();
    let gate = prompt_ends.clone();
    let harness = adapter_with(
        |flavor| flavor.interrupt_prompt_on_cancel = Some(true),
        move |native, _| {
            play(
                native,
                ScriptedPrompt {
                    gate: Some(gate.clone()),
                    ..answer(Ok(json!({ "stopReason": "cancelled" })))
                },
            );
        },
        |options| options.client_terminals = Some(AcpAdapterV2ClientTerminals::default()),
    )
    .await;
    harness.mcp_sessions.set(mcp_session(
        "thread",
        &endpoint,
        "Bearer stop-mcp-call-token",
    ));
    let mut open = harness.open(None).await;
    open.start(1).await;
    settle().await;
    let connected = soon(open.ask("handle_mcp_connect", json!({ "serverId": "t3-code" })))
        .await
        .unwrap();
    let call = tokio::spawn(open.ask(
        "handle_mcp_message",
        json!({
            "connectionId": connected["connectionId"],
            "method": "tools/call",
            "params": { "name": "task_status", "arguments": {} },
        }),
    ));
    soon(responding.wait()).await;
    assert!(!call.is_finished());

    let stop = tokio::spawn(
        open.runtime
            .interrupt_turn(open.interrupt(FIRST_TURN, false)),
    );
    assert!(soon(call).await.unwrap().is_err());
    soon(closed.wait()).await;
    soon(server).await.unwrap();
    prompt_ends.succeed(());
    soon(stop).await.unwrap().unwrap();
    assert_eq!(open.terminal().await["status"], "interrupted");
}

// 7734
#[tokio::test]
async fn a_failed_rollback_replacement_can_no_longer_report_anything() {
    let mutations = Arc::new(Mutex::new(
        Vec::<AcpCallback<AcpBackgroundTaskMutation>>::new(),
    ));
    let commands = Arc::new(Mutex::new(Vec::<Vec<Value>>::new()));
    let (captured, published) = (Arc::clone(&mutations), Arc::clone(&commands));
    let harness = adapter_with(
        |flavor| {
            continues(flavor);
            flavor.on_available_commands_update = Some(Arc::new(move |update| {
                lock(&published).push(update);
                Box::pin(std::future::ready(()))
            }));
            flavor.register_extensions = Some(Arc::new(move |context| {
                lock(&captured).push(context.apply_background_task_mutation);
                Box::pin(std::future::ready(Ok(())))
            }));
        },
        |native, number| match number {
            2 => native.calls.queue::<Started>(
                "start",
                Err(AcpError::transport(
                    "Forced first rollback replacement failure",
                    "test",
                )),
            ),
            3 => lock(&native.replay).push(in_session(json!({
                "sessionUpdate": "available_commands_update",
                "availableCommands": [{
                    "name": "staged-command",
                    "description": "published while the replacement starts",
                }],
            }))),
            _ => {}
        },
        |options| {
            options.continuation_requests = Some(Arc::new(|_| Box::pin(std::future::ready(()))));
        },
    )
    .await;
    let mut open = harness.open(None).await;
    soon(open.runtime.rollback_thread(rollback(open.thread.clone())))
        .await
        .unwrap();
    assert_eq!(open.agents.count(), 3);
    let names: Vec<Vec<Value>> = lock(&commands)
        .iter()
        .map(|update| {
            update
                .iter()
                .map(|command| command["name"].clone())
                .collect()
        })
        .collect();
    assert_eq!(names, [["staged-command"]]);

    open.sent_events().await;
    let stale = json!({
        "sessionId": "failed-replacement-session",
        "update": {
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "stale failed replacement callback" },
        },
    });
    let failed = open.agents.native(1).update_handler().unwrap();
    let _ = soon(failed(stale)).await;
    assert_eq!(open.sent_events().await, Vec::<Value>::new());
    // A replacement gets its extensions at the commit, so the failed one never had any.
    let handlers = lock(&mutations).clone();
    assert_eq!(handlers.len(), 2);
    handlers[1](AcpBackgroundTaskMutation {
        session_id: "mock-session-3".to_owned(),
        task_id: "stale-failed-replacement-task".to_owned(),
        status: AcpBackgroundTaskStatus::Running,
        output: None,
        report: None,
    })
    .await;
    assert!(!open.has_background_work().await);
}

// 7946
#[tokio::test]
async fn closes_the_runtime_when_the_agent_never_answers_session_close() {
    let harness = adapter(
        |_| {},
        |native, _| *lock(&native.close_gate) = Some(AcpDeferred::new()),
    )
    .await;
    let Open {
        runtime,
        events: _events,
        host,
        agents,
        ..
    } = harness.open(None).await;
    drop(runtime);
    settle().await;
    let native = agents.native(0);
    let calls = native.calls.calls();
    assert!(calls.contains(&"close_session") && !calls.contains(&"dispose"));
    host.advance(Duration::from_secs(10));
    settle().await;
    assert!(native.calls.calls().contains(&"dispose"));
}

// 8500
#[tokio::test]
async fn drains_native_cancellation_before_the_next_prompt() {
    let (answers, cancelled) = (AcpDeferred::new(), AcpDeferred::new());
    let (gate, cancel) = (answers.clone(), cancelled.clone());
    let harness = adapter(
        |flavor| {
            flavor.extract_subagent_update = Some(Arc::new(|tool| {
                let failed = tool.status == Some(AcpToolCallStatus::Failed);
                (tool.tool_call_id == "native-failed-tool").then(|| AcpAdapterV2SubagentUpdate {
                    prompt: "Run a command".to_owned(),
                    title: None,
                    suppress_normal_tool: !failed,
                    ..subagent_update(
                        "native-failed-tool",
                        if failed {
                            AcpSubagentUpdateStatus::Failed
                        } else {
                            AcpSubagentUpdateStatus::Running
                        },
                        failed.then_some("Permission denied"),
                    )
                })
            }));
            flavor.is_cancelled_tool_call = Some(Arc::new(|payload: &Value| {
                ["native-cancel-tool", "native-unseen-cancel-tool"]
                    .iter()
                    .any(|id| payload["update"]["toolCallId"] == *id)
            }));
        },
        move |native, _| {
            *lock(&native.cancel_gate) = Some(cancel.clone());
            let running = |id: &str, title: &str| {
                in_session(json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": id,
                    "title": title,
                    "kind": "execute",
                    "status": "in_progress",
                }))
            };
            play(
                native,
                ScriptedPrompt {
                    updates: vec![
                        running("native-cancel-tool", "Long command"),
                        running("native-failed-tool", "Failing command"),
                    ],
                    gate: Some(gate.clone()),
                    ..answer(Ok(json!({ "stopReason": "cancelled" })))
                },
            );
        },
    )
    .await;
    let mut open = harness.open(None).await;
    open.start(1).await;
    open.until(|event| event["turnItem"]["nativeItemRef"]["nativeId"] == "native-cancel-tool")
        .await;
    let stop = tokio::spawn(
        open.runtime
            .interrupt_turn(open.interrupt(FIRST_TURN, false)),
    );
    settle().await;
    assert!(open.agents.native(0).calls.calls().contains(&"cancel"));
    let says =
        |text: &str| json!([{ "type": "content", "content": { "type": "text", "text": text } }]);
    for update in [
        json!({
            "toolCallId": "native-failed-tool",
            "status": "failed",
            "content": says("Permission denied"),
        }),
        json!({
            "toolCallId": "native-cancel-tool",
            "status": "failed",
            "content": says("Cancelled."),
        }),
        json!({
            "toolCallId": "native-unseen-cancel-tool",
            "title": "Cancelled command",
            "kind": "execute",
            "status": "failed",
            "content": says("Cancelled."),
        }),
        // A later output-only update must not undo the interrupted status.
        json!({
            "toolCallId": "native-cancel-tool",
            "content": says("Cancelled. exit 130"),
        }),
    ] {
        let mut update = update;
        update["sessionUpdate"] = json!("tool_call_update");
        open.emit_update(in_session(update)).await;
    }
    open.emit_update(message("Request cancelled.")).await;
    answers.succeed(());
    settle().await;
    cancelled.succeed(());
    soon(stop).await.unwrap().unwrap();

    let events = open.until(|event| event["type"] == "turn.terminal").await;
    let terminal = events.last().unwrap();
    assert_eq!(
        (&terminal["status"], &terminal["providerTurnId"]),
        (&json!("interrupted"), &json!(FIRST_TURN))
    );
    let last = |matches: &dyn Fn(&Value) -> bool| {
        events
            .iter()
            .filter(|event| event["type"] == "turn_item.updated")
            .map(|event| &event["turnItem"])
            .rfind(|item| matches(item))
            .unwrap()
            .clone()
    };
    let tool = |id: &'static str| {
        last(&move |item| item["nativeItemRef"]["nativeId"] == id && item["type"] != "subagent")
    };
    let command = tool("native-cancel-tool");
    assert_eq!(command["status"], "interrupted");
    assert!(command["output"].as_str().unwrap().contains("exit 130"));
    assert_eq!(tool("native-unseen-cancel-tool")["status"], "interrupted");
    let failed = tool("native-failed-tool");
    assert_eq!(failed["status"], "failed");
    assert!(
        failed["output"]
            .as_str()
            .unwrap()
            .contains("Permission denied")
    );
    assert_eq!(last(&|item| item["type"] == "subagent")["status"], "failed");

    open.start(2).await;
    let next = open.terminal().await;
    assert_eq!(
        (&next["status"], &next["providerTurnId"]),
        (&json!("completed"), &json!(turn_id(2)))
    );
}
