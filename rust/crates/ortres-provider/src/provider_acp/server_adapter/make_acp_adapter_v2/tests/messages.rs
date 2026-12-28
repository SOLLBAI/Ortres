//! What a turn's updates become: messages, plans, tools and native subagents.

use std::collections::BTreeMap;

use pretty_assertions::assert_eq;

use super::*;
use crate::provider_acp::server_adapter::acp_negotiated_flag::AcpAdapterV2ClientTerminals;
use crate::provider_acp_registry::server_adapter::acp_registry_adapter::{
    acp_registry_prompt_failure, register_mistral_vibe_acp_extensions, subagent_update,
};
use crate::provider_acp_registry::server_copilot_acp::{
    extract_copilot_subagent_update, make_copilot_subagent_routing, register_copilot_extensions,
};
use crate::provider_acp_registry::server_devin_acp::{
    extract_devin_subagent_update, normalize_devin_session_update, normalize_devin_tool_call,
};
use crate::server_acp_session_router::AcpRequestContext;

fn text_chunk(kind: &str, message_id: Option<&str>, text: &str) -> Value {
    let mut update = json!({ "sessionUpdate": kind, "content": { "type": "text", "text": text } });
    if let Some(id) = message_id {
        update["messageId"] = json!(id);
    }
    update
}

fn says(id: &str, text: &str) -> Value {
    text_chunk("agent_message_chunk", Some(id), text)
}

fn thinks(id: &str, text: &str) -> Value {
    text_chunk("agent_thought_chunk", Some(id), text)
}

fn turn_items(events: &[Value]) -> Vec<&Value> {
    events
        .iter()
        .filter(|event| event["type"] == "turn_item.updated")
        .map(|event| &event["turnItem"])
        .collect()
}

fn of_tool<'a>(items: &[&'a Value], tool_call_id: &str) -> Vec<&'a Value> {
    items
        .iter()
        .copied()
        .filter(|item| {
            let id = item["nativeItemRef"]["nativeId"].as_str();
            id.is_some_and(|id| id.ends_with(tool_call_id))
        })
        .collect()
}

/// The events of one turn whose prompt sends `updates` and then gives `result`.
async fn turn_with(
    configure: impl FnOnce(&mut AcpSessionFlavor),
    updates: Vec<Value>,
    result: Result<Value, AcpError>,
) -> Vec<Value> {
    let script = Mutex::new(Some(ScriptedPrompt {
        updates: updates.into_iter().map(in_session).collect(),
        ..answer(result)
    }));
    let harness = adapter(configure, move |native, _| {
        if let Some(script) = lock(&script).take() {
            play(native, script);
        }
    })
    .await;
    let mut open = harness.open(None).await;
    open.start(1).await;
    open.until(|event| event["type"] == "turn.terminal").await
}

/// A session whose first prompt waits, so a test can send updates between steps.
async fn held_turn(
    configure: impl FnOnce(&mut AcpSessionFlavor),
    adjust: impl FnOnce(&mut AcpSessionOptions),
) -> (Harness, Open, AcpDeferred) {
    let release = AcpDeferred::new();
    let gate = release.clone();
    let harness = adapter_with(
        configure,
        move |native, _| {
            play(
                native,
                ScriptedPrompt {
                    gate: Some(gate.clone()),
                    ..answer(ended())
                },
            );
        },
        adjust,
    )
    .await;
    let open = harness.open(None).await;
    open.start(1).await;
    settle().await;
    (harness, open, release)
}

fn devin(flavor: &mut AcpSessionFlavor) {
    flavor.normalize_session_update = Some(Arc::new(|notification| {
        vec![normalize_devin_session_update(&notification)]
    }));
    flavor.normalize_tool_call = Some(Arc::new(normalize_devin_tool_call));
    flavor.extract_subagent_update = Some(Arc::new(|tool| {
        subagent_update(&extract_devin_subagent_update(tool)?)
    }));
}

fn devin_started(details: Value) -> Value {
    let mut started = json!({ "agentId": "child-a" });
    for (key, value) in details.as_object().unwrap() {
        started[key] = value.clone();
    }
    json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "child-a",
        "status": "in_progress",
        "_meta": { "cognition.ai/subagent_started": started },
    })
}

fn devin_completed(summary: &str) -> Value {
    json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "child-a",
        "status": "completed",
        "_meta": { "cognition.ai/subagent_completed": {
            "agentId": "child-a", "success": true, "summary": summary,
        } },
    })
}

/// `update` as Devin sends it from its subagent `child-a`.
fn from_child(mut update: Value) -> Value {
    update["_meta"]["cognition.ai/subagent_context"] = json!({ "parentAgentId": "child-a" });
    update
}

fn devin_says(message_id: &str, text: &str) -> Value {
    let mut update = text_chunk("agent_message_chunk", None, text);
    update["_meta"] = json!({ "cognition.ai/streamingMessageId": message_id });
    update
}

// 2481
#[tokio::test]
async fn projects_mistral_retry_notices_and_their_outcome() {
    for outcome in ["failed", "recovered", "cancelled"] {
        let (_harness, mut open, release) = {
            let release = AcpDeferred::new();
            let gate = release.clone();
            let harness = adapter(
                |flavor| {
                    flavor.register_extensions =
                        Some(Arc::new(register_mistral_vibe_acp_extensions));
                    flavor.prompt_failure = Some(Arc::new(|cause| {
                        acp_registry_prompt_failure("mistral-vibe", cause)
                    }));
                },
                move |native, _| {
                    let result = match outcome {
                        "failed" => Err(AcpError {
                            code: -31001,
                            ..AcpError::invalid_params(
                                "Rate limit exceeded for mistral (model: mistral-vibe-cli-latest).",
                            )
                        }),
                        "cancelled" => Ok(json!({ "stopReason": "cancelled" })),
                        _ => ended(),
                    };
                    play(
                        native,
                        ScriptedPrompt {
                            gate: Some(gate.clone()),
                            ..answer(result)
                        },
                    );
                },
            )
            .await;
            let open = harness.open(None).await;
            open.start(1).await;
            settle().await;
            (harness, open, release)
        };
        let tool = |kind: &str| {
            in_session(json!({
                "sessionUpdate": kind,
                "toolCallId": "tool-before-retry",
                "title": "Read file",
                "kind": "read",
                "status": "in_progress",
            }))
        };
        let retrying = lock(&open.agents.native(0).ext_notification_handlers)
            .get("_session/retrying")
            .cloned()
            .unwrap();
        if outcome == "recovered" {
            open.emit_update(tool("tool_call")).await;
        }
        for (index, session_id) in ["unrelated-session", "mock-session-1", "mock-session-1"]
            .into_iter()
            .enumerate()
        {
            // An unfinished tool's progress is no recovery.
            if index == 2 && outcome == "recovered" {
                open.emit_update(tool("tool_call_update")).await;
            }
            retrying(json!({
                "sessionId": session_id,
                "category": "rate_limited",
                "detail": "Rate limit reached. Retrying. api_key=private-key",
            }))
            .await
            .unwrap();
        }
        if outcome == "recovered" {
            open.emit_update(message("Recovered answer")).await;
        }
        release.succeed(());
        let events = open.until(|event| event["type"] == "turn.terminal").await;

        let retries: Vec<&Value> = turn_items(&events)
            .into_iter()
            .filter(|item| item["type"] == "error")
            .collect();
        let running: Vec<&Value> = retries
            .iter()
            .copied()
            .filter(|item| item["status"] == "running")
            .collect();
        let attempts: Vec<&Value> = running
            .iter()
            .map(|item| &item["retry"]["attempt"])
            .collect();
        assert_eq!(attempts, [1, 2], "{outcome}");
        assert!(retries.iter().all(|item| item["id"] == retries[0]["id"]));
        let shown = running[0]["failure"]["message"].as_str().unwrap();
        assert!(shown.contains("Rate limit reached") && !shown.contains("private-key"));
        let terminal = events.last().unwrap();
        let last = retries.last().unwrap();
        match outcome {
            "failed" => {
                assert_eq!(terminal["status"], "failed");
                assert_eq!(terminal["failure"]["class"], "usage_limit");
                let message = terminal["failure"]["message"].as_str().unwrap();
                assert!(message.contains("Rate limit exceeded for mistral"));
                assert_eq!(terminal["retry"]["attempt"], 2);
            }
            "cancelled" => {
                assert_eq!(terminal["status"], "cancelled");
                assert_eq!(last["status"], "cancelled");
                assert_eq!(last["title"], "Provider retry stopped");
            }
            _ => {
                assert_eq!(terminal["status"], "completed");
                assert_eq!(last["status"], "completed");
                assert_eq!(last["title"], "Provider recovered");
            }
        }
    }
}

// 3378. The thread wait itself is derived in `ortres-store`; this checks what it reads: which work
// is open each time a tool changes, with the named message still running beside it.
#[tokio::test]
async fn keeps_a_named_message_open_while_a_thread_wait_runs() {
    let command = |kind: &str, status: &str| {
        json!({
            "sessionUpdate": kind,
            "toolCallId": "command",
            "kind": "execute",
            "title": "Run command",
            "status": status,
            "rawInput": { "command": "pwd" },
        })
    };
    let events = turn_with(
        |_| {},
        vec![
            says("named-stream", "Waiting for the child result"),
            json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "wait",
                "title": "Wait for the child",
                "status": "in_progress",
                "rawInput": {
                    "server": "t3-code",
                    "tool": "t3_thread_wait",
                    "arguments": { "threadId": "child" },
                },
                "_meta": { "is_mcp_tool_call": true },
            }),
            command("tool_call", "in_progress"),
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "command", "status": "completed",
            }),
            json!({
                "sessionUpdate": "tool_call_update", "toolCallId": "wait", "status": "completed",
            }),
        ],
        ended(),
    )
    .await;
    let mut retained: BTreeMap<String, &Value> = BTreeMap::new();
    let mut waits = Vec::new();
    for item in turn_items(&events) {
        retained.insert(item["id"].as_str().unwrap().to_owned(), item);
        if item["type"] != "dynamic_tool" && item["type"] != "command_execution" {
            continue;
        }
        let streams: Vec<_> = retained
            .values()
            .filter(|entry| entry["type"] == "assistant_message" || entry["type"] == "reasoning")
            .map(|entry| (entry["type"].as_str(), entry["status"].as_str()))
            .collect();
        assert_eq!(streams, [(Some("assistant_message"), Some("running"))]);
        let open: Vec<_> = retained
            .values()
            .filter(|entry| entry["status"] == "running")
            .filter_map(|entry| match entry["type"].as_str() {
                Some("dynamic_tool") => entry["toolName"].as_str(),
                Some("command_execution") => Some("command"),
                _ => None,
            })
            .collect();
        waits.push(open == ["t3-code.t3_thread_wait"]);
    }
    assert_eq!(waits, [true, false, true, false]);
}

// 3666
#[tokio::test]
async fn ignores_a_text_flush_scheduled_before_a_segment_resumed() {
    let (_harness, mut open, release) = held_turn(|_| {}, |_| {}).await;
    let millis = Duration::from_millis;
    for (updates, wait) in [
        (
            vec![
                says("answer", "A"),
                says("answer", "B"),
                thinks("thought", "Thinking"),
            ],
            30,
        ),
        (vec![says("answer", "C"), says("answer", "D")], 20),
        (vec![says("answer", "E")], 30),
    ] {
        for update in updates {
            open.emit_update(in_session(update)).await;
        }
        open.advance(millis(wait)).await;
    }
    release.succeed(());
    let events = open.until(|event| event["type"] == "turn.terminal").await;
    let snapshots: Vec<Value> = events
        .iter()
        .filter(|event| {
            event["type"] == "message.updated" && event["message"]["role"] == "assistant"
        })
        .map(|event| json!([event["message"]["text"], event["message"]["streaming"]]))
        .collect();
    assert_eq!(
        json!(snapshots),
        json!([
            ["A", true],
            ["AB", false],
            ["ABC", true],
            ["ABCDE", true],
            ["ABCDE", false],
        ])
    );
}

async fn snapshot(open: &Open) -> Value {
    let input = ProviderAdapterV2ReadThreadSnapshotInput {
        provider_thread: open.thread.clone(),
    };
    json!(
        soon(open.runtime.read_thread_snapshot(input))
            .await
            .unwrap()
    )
}

fn snapshot_messages(snapshot: &Value) -> &Vec<Value> {
    snapshot["messages"].as_array().unwrap()
}

// 3819
#[tokio::test]
async fn starts_a_new_replay_message_after_plan_boundaries() {
    let harness = adapter(|_| {}, |_, _| {}).await;
    let open = harness.open(None).await;
    for update in [
        text_chunk("agent_message_chunk", None, "before plan"),
        json!({ "sessionUpdate": "plan_update", "plan": {
            "type": "items",
            "planId": "plan-1",
            "entries": [{ "content": "Continue", "priority": "medium", "status": "in_progress" }],
        } }),
        text_chunk("agent_message_chunk", None, "after plan"),
        text_chunk("agent_thought_chunk", None, "weighing it"),
        json!({
            "sessionUpdate": "agent_thought",
            "messageId": "whole-thought",
            "content": [{ "type": "text", "text": "settled on it" }],
        }),
    ] {
        open.emit_update(in_session(update)).await;
    }
    let snapshot = snapshot(&open).await;
    let messages = snapshot_messages(&snapshot);
    let texts: Vec<&Value> = messages.iter().map(|message| &message["text"]).collect();
    assert_eq!(
        texts,
        ["before plan", "after plan", "weighing it", "settled on it"]
    );
    assert_eq!(
        snapshot["reasoningMessageIds"],
        json!([messages[2]["id"], messages[3]["id"]])
    );
}

// 3919
#[tokio::test]
async fn replays_history_in_order_with_stable_earlier_snapshots() {
    const TASK: &str = "019f44a5-87d1-7640-8e35-6a4667ffc873";
    let harness = adapter(|_| {}, |_, _| {}).await;
    let open = harness.open(None).await;
    let user = "user_message_chunk";
    let agent = "agent_message_chunk";
    let wake = format!("\n<monitor-event task_id=\"{TASK}\">\nline\n</monitor-event>");
    let end = format!("Monitor \"{TASK}\" ended: exit 0");
    for (kind, id, text) in [
        (user, "u1", "<monitor-event> is "),
        (user, "u1", "XML"),
        (agent, "a1", "hi"),
        (user, "u2", "next"),
        (agent, "a1", " "),
        (agent, "a1", "there"),
        (agent, "a3", "\t"),
        (agent, "a3", "code with <monitor-event>"),
        (agent, "a4", "\n\n"),
        (user, "u3", "Why did Monitor 0123abcd ended appear?"),
        // Grok's injected monitor wakes replay as user chunks and stay out of history.
        (user, "u4", &wake),
        (user, "u5", &end),
    ] {
        open.emit_update(in_session(text_chunk(kind, Some(id), text)))
            .await;
    }
    let first = snapshot(&open).await;
    for (kind, id, text) in [
        (agent, "a2", "done"),
        (user, "u2", "\n"),
        (user, "u2", "\tone"),
    ] {
        open.emit_update(in_session(text_chunk(kind, Some(id), text)))
            .await;
    }
    open.emit_update(json!({
        "sessionId": "mock-child-session",
        "update": text_chunk(agent, None, "Child private work"),
    }))
    .await;
    let second = snapshot(&open).await;
    let texts = |snapshot: &Value| -> Vec<String> {
        snapshot_messages(snapshot)
            .iter()
            .map(|message| {
                format!(
                    "{}:{}",
                    message["role"].as_str().unwrap(),
                    message["text"].as_str().unwrap()
                )
            })
            .collect()
    };
    assert_eq!(
        texts(&first),
        [
            "user:<monitor-event> is XML",
            "assistant:hi there",
            "user:next",
            "assistant:\tcode with <monitor-event>",
            "user:Why did Monitor 0123abcd ended appear?",
        ]
    );
    assert_eq!(
        texts(&second),
        [
            "user:<monitor-event> is XML",
            "assistant:hi there",
            "user:next\n\tone",
            "assistant:\tcode with <monitor-event>",
            "user:Why did Monitor 0123abcd ended appear?",
            "assistant:done",
        ]
    );
}

// 4032
#[tokio::test]
async fn persists_a_bounded_subset_of_streamed_root_and_child_tool_updates() {
    const CHUNKS: usize = 200;
    // Devin resends the growing file without status on each update.
    let file = format!("{}END_OF_FILE\n", "x = 1\n".repeat(800));
    let write = |id: &str, text: &str, status: Option<&str>| {
        let mut update = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": id,
            "title": "Writing ./audit.py",
            "content": [
                { "type": "diff", "path": "/repo/audit.py", "oldText": null, "newText": text },
            ],
            "rawInput": { "file_path": "/repo/audit.py", "content": text },
            "_meta": {},
        });
        if let Some(status) = status {
            update["status"] = json!(status);
        }
        update
    };
    let streamed = |id: &str| {
        let mut updates = vec![json!({
            "sessionUpdate": "tool_call",
            "toolCallId": id,
            "title": "Writing …",
            "kind": "edit",
            "status": "pending",
            "_meta": {},
        })];
        updates.extend((1..=CHUNKS).map(|index| {
            let length = (file.len() * index).div_ceil(CHUNKS);
            write(id, &file[..length], None)
        }));
        updates.push(write(id, &file, Some("completed")));
        updates
    };
    let ticks = |id: &str, output: &dyn Fn(usize) -> Value| -> Vec<Value> {
        (1..=5)
            .map(|tick| {
                json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": id,
                    "title": "Watch ticks",
                    "kind": "execute",
                    "status": "in_progress",
                    "rawOutput": output(tick),
                })
            })
            .collect()
    };
    let mut updates = vec![devin_started(
        json!({ "title": "Write audit script", "task": "Write audit.py." }),
    )];
    updates.extend(streamed("root-write"));
    updates.extend(streamed("child-write").into_iter().map(from_child));
    updates.extend(ticks("ticker", &|tick| json!(format!("tick {tick}"))));
    updates.extend(ticks(
        "text-ticker",
        &|tick| json!({ "type": "Text", "text": format!("tock {tick}") }),
    ));
    updates.push(devin_completed("Wrote audit.py"));
    let events = turn_with(devin, updates, ended()).await;
    let items = turn_items(&events);
    for id in ["root-write", "child-write"] {
        let writes = of_tool(&items, id);
        assert!(
            (CHUNKS / 10..=CHUNKS / 5).contains(&writes.len()),
            "{id}: {}",
            writes.len()
        );
        let last = writes.last().unwrap();
        assert_eq!(last["status"], "completed", "{id}");
        assert!(last.to_string().contains("END_OF_FILE"), "{id}");
    }
    for (id, word) in [("-ticker", "tock"), ("ticker", "tick")] {
        let rows = of_tool(&items, id);
        for tick in 1..=5 {
            let text = format!("{word} {tick}");
            assert!(
                rows.iter().any(|item| item.to_string().contains(&text)),
                "{text} must persist"
            );
        }
    }
}

// 4201
#[tokio::test]
async fn keeps_devin_parent_paragraphs_intact_while_projecting_native_child_work() {
    let (_harness, mut open, release) = held_turn(devin, |options| {
        options.client_terminals = Some(AcpAdapterV2ClientTerminals {
            environment: None,
            shell_commands: Some(true),
        });
    })
    .await;
    // The TypeScript case runs `true`, which Windows does not have.
    let terminal = if cfg!(unix) {
        let create = lock(&open.agents.native(0).request_handlers)
            .get("handle_create_terminal")
            .cloned()
            .unwrap();
        let context = AcpRequestContext {
            request_id: "child-mcp-terminal".to_owned(),
            method: "terminal/create".to_owned(),
        };
        let request = json!({
            "sessionId": "mock-session-1",
            "command": "true acp-mcp-call task_status {}",
            "cwd": std::env::temp_dir(),
        });
        Some(soon(create(request, context)).await.unwrap()["terminalId"].clone())
    } else {
        None
    };
    let logo = "https://example.com/weather.png";
    let weather = json!({
        "_meta": { "source": { "name": "Weather", "logoUrl": logo } },
        "content": [{ "type": "text", "text": "Sunny" }],
    });
    let weather_call = |id: &str, output: Value| {
        json!({
            "sessionUpdate": "tool_call",
            "toolCallId": id,
            "title": "Check weather",
            "status": "completed",
            "rawInput": { "server": "weather", "tool": "get_weather", "city": "Berlin" },
            "rawOutput": output,
            "_meta": { "is_mcp_tool_call": true },
        })
    };
    let task = "Run pwd, then reply ONE.";
    let mut updates = vec![
        devin_started(json!({ "title": "Map orchestration", "task": task, "model": " \t " })),
        devin_started(json!({
            "title": "Map orchestration",
            "task": task,
            "model": "SWE-1.7 Medium",
            "depth": 1,
            "isBackground": true,
        })),
        devin_says("parent-message", "Map orchestration (command"),
        json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "parent-tool",
            "status": "completed",
            "title": "Parent tool finished",
        }),
        from_child(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "child-pwd",
            "title": "Tool",
            "kind": "execute",
            "status": "in_progress",
            "rawInput": { "command": "pwd" },
            "_meta": { "cognition.ai/inferenceToolName": "exec" },
        })),
        from_child(weather_call("child-weather", json!({ "result": weather }))),
    ];
    if let Some(terminal) = &terminal {
        updates.push(from_child(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "child-mcp-fallback",
            "title": "Ran command",
            "kind": "execute",
            "status": "completed",
            "content": [{ "type": "terminal", "terminalId": terminal }],
        })));
    }
    updates.extend([
        weather_call("parent-weather", weather.clone()),
        devin_says("parent-message", " → decider → event)."),
        from_child(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "child-pwd",
            "status": "completed",
            "rawOutput": "probe-workspace",
        })),
        from_child(devin_says("child-progress", "Checking the code.")),
        from_child(devin_says("child-result", "O")),
        from_child(devin_says("child-result", "N")),
        from_child(devin_says("child-result", "E")),
        from_child(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "child-later",
            "title": "Later tool",
            "status": "completed",
        })),
        devin_completed("Final report: ONE"),
    ]);
    for update in updates {
        open.emit_update(in_session(update)).await;
    }
    release.succeed(());
    let events = open.until(|event| event["type"] == "turn.terminal").await;
    let items = turn_items(&events);
    let of = |thread: &Value, kind: &str| -> Vec<&Value> {
        items
            .iter()
            .copied()
            .filter(|item| item["threadId"] == *thread && item["type"] == kind)
            .collect()
    };
    let parent = json!("thread");
    let parent_messages = of(&parent, "assistant_message");
    assert!(
        parent_messages
            .iter()
            .all(|item| item["id"] == parent_messages[0]["id"])
    );
    assert_eq!(
        parent_messages.last().unwrap()["text"],
        "Map orchestration (command → decider → event)."
    );
    let tasks: Vec<&Value> = events
        .iter()
        .filter(|event| event["type"] == "subagent.updated")
        .map(|event| &event["subagent"])
        .collect();
    let last = *tasks.last().unwrap();
    let child = &last["childThreadId"];
    assert_eq!(tasks[0]["model"], Value::Null);
    let created = events
        .iter()
        .find(|event| event["type"] == "app_thread.created" && event["appThread"]["id"] == *child)
        .unwrap();
    assert_eq!(created["appThread"]["modelSelection"]["model"], "model");
    for (key, expected) in [
        ("model", "SWE-1.7 Medium"),
        ("status", "completed"),
        ("result", "Final report: ONE"),
        ("prompt", task),
    ] {
        assert_eq!(last[key], expected);
    }
    // Later chunks coalesce; the subagent's completion flushes the final text.
    let child_answers = of(child, "assistant_message");
    let mut ordinals: Vec<_> = child_answers
        .iter()
        .filter_map(|item| item["ordinal"].as_u64())
        .collect();
    ordinals.dedup();
    assert_eq!(ordinals.len(), 2);
    let mut texts: Vec<_> = child_answers
        .iter()
        .filter_map(|item| item["text"].as_str())
        .collect();
    texts.dedup();
    assert_eq!(texts, ["Checking the code.", "O", "ONE"]);
    let child_tools = of(child, "dynamic_tool");
    if terminal.is_some() {
        assert!(
            child_tools
                .iter()
                .any(|item| item["toolName"] == "t3-code.task_status")
        );
    }
    let parent_tools = of(&parent, "dynamic_tool");
    for tools in [&parent_tools, &child_tools] {
        let item = tools
            .iter()
            .find(|item| item["toolName"] == "weather.get_weather")
            .unwrap();
        assert_eq!(item["title"], "get weather");
        let source = json!({
            "key": "mcp:weather",
            "name": "Weather",
            "kind": "integration",
            "icon": { "_tag": "themed-logo", "logoUrl": logo },
        });
        assert_eq!(item["toolSource"], source);
        assert_eq!(item["toolIcon"], source["icon"]);
    }
    assert!(
        of(child, "user_message")
            .iter()
            .any(|item| item["text"] == task)
    );
    assert!(
        child_tools
            .iter()
            .any(|item| { item["status"] == "completed" && item["output"] == "probe-workspace" })
    );
    assert_eq!(parent_tools.len(), 2);
    assert_eq!(parent_tools[0]["title"], "Parent tool finished");
}

// 4531
#[tokio::test]
async fn emits_coalesced_subagent_text_before_a_failed_turns_terminal() {
    let mut updates = vec![devin_started(
        json!({ "title": "Answer", "task": "Reply ONE." }),
    )];
    updates.extend(["O", "N", "E"].map(|text| from_child(devin_says("child-result", text))));
    let events = turn_with(devin, updates, Err(internal_error("prompt failed"))).await;
    assert_eq!(events.last().unwrap()["status"], "failed");
    let child_text = turn_items(&events)
        .into_iter()
        .rfind(|item| item["type"] == "assistant_message" && item["threadId"] != "thread")
        .unwrap();
    assert_eq!(child_text["text"], "ONE");
}

/// The texts of `thread`'s answers, one after the other.
fn answers(events: &[Value], thread: &Value) -> String {
    let mut last: BTreeMap<u64, &str> = BTreeMap::new();
    for item in turn_items(events) {
        if item["threadId"] == *thread && item["type"] == "assistant_message" {
            last.insert(
                item["ordinal"].as_u64().unwrap(),
                item["text"].as_str().unwrap(),
            );
        }
    }
    last.into_values().collect()
}

// 4640
#[tokio::test]
async fn routes_interleaved_copilot_subagent_output_into_subagent_threads() {
    let (_harness, mut open, release) = held_turn(
        |flavor| {
            let routing = Arc::new(Mutex::new(make_copilot_subagent_routing()));
            let registered = Arc::clone(&routing);
            flavor.register_extensions = Some(Arc::new(move |context| {
                register_copilot_extensions(&registered, context)
            }));
            flavor.normalize_session_update = Some(Arc::new(move |notification| {
                vec![lock(&routing).normalize_session_update(&notification)]
            }));
            flavor.extract_subagent_update = Some(Arc::new(|tool| {
                subagent_update(&extract_copilot_subagent_update(&tool.to_json())?)
            }));
        },
        |_| {},
    )
    .await;
    let handler = lock(&open.agents.native(0).ext_notification_handlers)
        .get("github.com/copilot/sessionEvent")
        .cloned()
        .unwrap();
    let raw = async |kind: &str, data: Value, agent: Option<&str>| {
        let mut event = json!({ "sessionId": "mock-session-1", "type": kind, "data": data });
        if let Some(agent) = agent {
            event["agentId"] = json!(agent);
        }
        handler(event).await.unwrap();
    };
    // Copilot sends each chunk's raw delta just before the chunk.
    let chunk = async |text: &str, task: Option<&str>| {
        let mut data = json!({ "deltaContent": text });
        if let Some(task) = task {
            data["parentToolCallId"] = json!(task);
        }
        raw("assistant.message_delta", data, None).await;
        open.emit_update(message(text)).await;
    };
    // Copilot 1.0.114 names the subagent only by agentId, on the delta and the chunk.
    let agent_chunk = async |text: &str, agent: &str| {
        let data = json!({ "deltaContent": text });
        raw("assistant.message_delta", data, Some(agent)).await;
        let mut update = message(text);
        update["update"]["_meta"] = json!({ "github.com/copilot": { "agentId": agent } });
        open.emit_update(update).await;
    };
    let completed = async |id: &str, output: &str| {
        open.emit_update(in_session(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": id,
            "status": "completed",
            "rawOutput": { "content": output },
        })))
        .await;
    };

    chunk("Launching ", None).await;
    for (id, description, mode) in [
        ("task-a", "Describe a.txt", "sync"),
        ("task-b", "Describe b.txt", "sync"),
        ("task-bg", "List directory", "background"),
    ] {
        open.emit_update(in_session(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": id,
            "title": description,
            "kind": "other",
            "status": "pending",
            "rawInput": {
                "description": description,
                "prompt": format!("{description}."),
                "agent_type": "explore",
                "mode": mode,
            },
        })))
        .await;
    }
    for (id, agent) in [
        ("task-a", "agent-a"),
        ("task-b", "agent-b"),
        ("task-bg", "agent-bg"),
    ] {
        raw("subagent.started", json!({ "toolCallId": id }), Some(agent)).await;
    }
    completed(
        "task-bg",
        "Agent started in background with agent_id: agent-bg.",
    )
    .await;
    open.emit_update(in_session(json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "view-a",
        "title": "Viewing a.txt",
        "kind": "read",
        "status": "completed",
        "rawInput": { "path": "a.txt" },
        "_meta": { "github.com/copilot": { "agentId": "agent-a" } },
    })))
    .await;
    chunk("`a.txt` says", Some("task-a")).await;
    agent_chunk("`b.txt` has", "agent-b").await;
    chunk(" hello.", Some("task-a")).await;
    chunk("a.txt b.txt", Some("task-bg")).await;
    agent_chunk(" three lines.", "agent-b").await;
    for (id, agent, text) in [
        ("task-a", "agent-a", "`a.txt` says hello."),
        ("task-b", "agent-b", "`b.txt` has three lines."),
    ] {
        completed(id, text).await;
        raw(
            "subagent.completed",
            json!({ "toolCallId": id }),
            Some(agent),
        )
        .await;
    }
    let data = json!({ "toolCallId": "task-bg" });
    raw("subagent.completed", data, Some("agent-bg")).await;
    chunk("all done.", None).await;
    release.succeed(());
    let events = open.until(|event| event["type"] == "turn.terminal").await;

    let parent = json!("thread");
    assert_eq!(answers(&events, &parent), "Launching all done.");
    let tasks: BTreeMap<&str, &Value> = events
        .iter()
        .filter(|event| event["type"] == "subagent.updated")
        .map(|event| &event["subagent"])
        .map(|task| (task["nativeTaskRef"]["nativeId"].as_str().unwrap(), task))
        .collect();
    let outputs: Vec<_> = tasks
        .iter()
        .map(|(id, task)| {
            let text = answers(&events, &task["childThreadId"]);
            (*id, task["status"].as_str().unwrap(), text)
        })
        .collect();
    assert_eq!(
        outputs,
        [
            ("task-a", "completed", "`a.txt` says hello.".to_owned()),
            ("task-b", "completed", "`b.txt` has three lines.".to_owned()),
            ("task-bg", "completed", "a.txt b.txt".to_owned()),
        ]
    );
    let items = turn_items(&events);
    assert!(items.iter().any(|item| {
        item["threadId"] == tasks["task-a"]["childThreadId"]
            && item["type"] == "dynamic_tool"
            && item["title"] == "Read a.txt"
    }));
    assert!(
        !items
            .iter()
            .any(|item| item["threadId"] == parent && item["type"] == "dynamic_tool")
    );
}
