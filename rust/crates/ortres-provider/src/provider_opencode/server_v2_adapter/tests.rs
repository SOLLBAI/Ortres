//! Cases of `OpenCode2AdapterV2.test.ts` on tools, todo lists, texts, retries, usage, shells and
//! subagents, on the functions the event stream calls.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::replaying::ToolResult;
use super::test_support::{DIRECTORY, Harness, SESSION, THREAD, located, rows, turn_items};
use super::{
    BlockKind, BlockRef, CacheTokens, CallStatus, Compaction, ShellLaunch, Tokens, Tool,
    TrackedShell, TrackedShellFields, TurnTerminal, WorkStatus, now_iso,
};
use crate::adapter_event::{OrchestrationV2ProviderFailureClass, ThreadDisposition};
use crate::provider_acp::server_adapter::compact_tool_output::html_render_from_tool_item;
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::provider_opencode::server_tool_items::sent_message_from_tool_item;
use crate::provider_opencode::server_v2_open_code2_client::test_server::model_info;
use crate::server_mcp_provider_sessions::HtmlRenderReference;
use crate::server_notification::{BackgroundWorkReport, NotificationOutcome};

const MCP_SERVER: &str = "t3-code-c26f2f1fb6fbbcc2";

fn result(output: &str, metadata: Value) -> ToolResult {
    ToolResult {
        output: Some(output.to_owned()),
        metadata: Some(metadata),
        ..ToolResult::default()
    }
}

fn failed(message: &str) -> TurnTerminal {
    TurnTerminal::Failed(make_provider_failure(&ProviderFailureInput {
        message: Some(message),
        class: Some(OrchestrationV2ProviderFailureClass::ProviderError),
        ..ProviderFailureInput::default()
    }))
}

fn finish(harness: &Harness, terminal: &TurnTerminal) {
    harness
        .session
        .finish_turn(&harness.state, terminal, ThreadDisposition::Reusable);
}

fn say(harness: &Harness, id: &str, text: &str) {
    let block = BlockRef {
        assistant_message_id: id.to_owned(),
        ordinal: 0,
    };
    let (state, turn) = (&harness.state, &harness.turn);
    let text = text.to_owned();
    harness
        .session
        .emit_text(state, turn, &block, BlockKind::Text, |_| text, true, None);
}

// TS: "projects successful native todo updates into one checklist"
#[tokio::test]
async fn projects_successful_native_todo_updates_into_one_checklist() {
    let harness = Harness::quiet().await;
    let updates = [
        json!([
            { "content": " Inspect code ", "status": "completed" },
            { "content": "Implement", "status": "in_progress" },
            { "content": "Verify", "status": "pending" },
            { "content": "Abandoned", "status": "cancelled" },
        ]),
        json!([{ "content": "Inspect code", "status": "completed" }]),
        json!([{ "content": "Abandoned", "status": "cancelled" }]),
        json!([]),
        json!([{ "content": "Follow up", "status": "pending" }]),
    ];
    let emit = |id: &str, status, metadata: Value| {
        harness.tool(id, "todowrite", json!({}));
        let result = result("Todos updated", metadata);
        let (state, turn) = (&harness.state, &harness.turn);
        harness
            .session
            .emit_tool(state, turn, id, status, Some(&result));
    };
    emit("call-denied", WorkStatus::Failed, json!({}));
    let unknown = json!({ "todos": [{ "content": "Unknown", "status": "new-status" }] });
    emit("call-malformed", WorkStatus::Completed, unknown);
    for (index, todos) in updates.into_iter().enumerate() {
        let id = format!("call-todo-{index}");
        emit(&id, WorkStatus::Running, json!({}));
        emit(&id, WorkStatus::Completed, json!({ "todos": todos }));
    }
    let events = harness.events().await;
    let plans = rows(&events, "plan.updated", "plan");
    let steps: Vec<Vec<(Value, Value)>> = plans
        .iter()
        .map(|plan| {
            let steps = plan["steps"].as_array().unwrap().iter();
            steps
                .map(|step| (step["text"].clone(), step["status"].clone()))
                .collect()
        })
        .collect();
    let step = |text: &str, status: &str| (json!(text), json!(status));
    assert_eq!(
        steps,
        [
            vec![
                step("Inspect code", "completed"),
                step("Implement", "running"),
                step("Verify", "pending"),
            ],
            vec![step("Inspect code", "completed")],
            vec![],
            vec![],
            vec![step("Follow up", "pending")],
        ]
    );
    assert!(plans.iter().all(|plan| plan["id"] == plans[0]["id"]));
    assert_eq!(plans[0]["steps"][0]["id"], plans[1]["steps"][0]["id"]);
    let statuses: Vec<&Value> = plans.iter().map(|plan| &plan["status"]).collect();
    assert_eq!(
        statuses,
        ["active", "completed", "completed", "completed", "active"]
    );
    let checklists = turn_items(&events, "todo_list");
    assert_eq!(checklists.len(), 5);
    for (checklist, plan) in checklists.iter().zip(&plans) {
        assert_eq!(checklist["id"], checklists[0]["id"]);
        assert_eq!(checklist["steps"], plan["steps"]);
        assert_eq!(checklist["status"], "completed");
    }
    let tools: Vec<(String, Value)> = turn_items(&events, "dynamic_tool")
        .iter()
        .map(|item| {
            let native_id = item["nativeItemRef"]["nativeId"]
                .as_str()
                .unwrap()
                .to_owned();
            (native_id, item["status"].clone())
        })
        .collect();
    assert_eq!(
        tools,
        [
            ("attempt:1:call-denied".to_owned(), json!("failed")),
            ("attempt:1:call-malformed".to_owned(), json!("completed")),
        ]
    );
}

#[tokio::test]
async fn repeated_tool_ids_in_other_turns_and_threads_produce_separate_rows() {
    let harness = Harness::quiet().await;
    let second = super::turn_item::make_turn(
        harness.turn.input.clone(),
        json!({
            "id": "provider-turn:2",
            "providerThreadId": "provider-thread:1",
            "nodeId": "node:root",
            "nativeTurnRef": { "nativeId": "msg_t3_turn_2" },
            "ordinal": 2,
            "status": "running",
        }),
        "attempt:2:",
        false,
    );
    let mut other_owner = harness.turn.input.clone();
    other_owner.thread_id = "thread:opencode2-other".to_owned();
    let third = super::turn_item::make_turn(
        other_owner,
        json!({
            "id": "provider-turn:3",
            "providerThreadId": "provider-thread:1",
            "nodeId": "node:root",
            "nativeTurnRef": { "nativeId": "msg_t3_turn_3" },
            "ordinal": 3,
            "status": "running",
        }),
        "attempt:3:",
        false,
    );
    let result = result("done", json!({}));
    for turn in [harness.turn.as_ref(), second.as_ref(), third.as_ref()] {
        turn.fields().tools.insert(
            "call-repeat".to_owned(),
            Tool {
                name: "read".to_owned(),
                input: json!({}),
            },
        );
        harness.session.emit_tool(
            &harness.state,
            turn,
            "call-repeat",
            WorkStatus::Completed,
            Some(&result),
        );
    }
    let events = harness.events().await;
    let ids: Vec<String> = turn_items(&events, "dynamic_tool")
        .iter()
        .filter_map(|item| item["nativeItemRef"]["nativeId"].as_str())
        .filter(|id| id.ends_with(":call-repeat"))
        .map(str::to_owned)
        .collect();
    assert_eq!(
        ids,
        [
            "attempt:1:call-repeat",
            "attempt:2:call-repeat",
            "attempt:3:call-repeat",
        ]
    );
}

// TS: "shows each page a Code Mode script published, whatever the script returned", and the taking
// half of "keeps a script replayed after a reconnect from taking a later script's page"
#[tokio::test]
async fn shows_each_page_a_script_published_once() {
    let harness = Harness::quiet().await;
    let mcp = &harness.session.mcp_sessions;
    let pages = [
        ("<p>orbits</p>", "Orbits", 480.0),
        ("<p>scale</p>", "Scale", 1490.0),
    ];
    for (index, (html, title, height)) in pages.iter().enumerate() {
        let reference = HtmlRenderReference {
            attachment_id: format!(
                "thread_opencode2-adapter-0000000{index}-0000-4000-8000-000000000000-html"
            ),
            title: (*title).to_owned(),
            height: *height,
            heights: None,
        };
        mcp.record_html_render(THREAD, html, None, title, *height, reference);
    }
    let input = |index: usize| {
        let (html, title, height) = pages[index];
        json!({ "html": html, "title": title, "height": height })
    };
    let returned = json!({ "htmlRender": {
        "attachmentId": "thread_opencode2-adapter-00000000-0000-4000-8000-000000000000-html",
        "title": "Orbits",
        "height": 480,
    } });
    let render = format!("{MCP_SERVER}.html_render");
    let metadata = json!({ "toolCalls": [
        { "tool": "search", "status": "completed", "input": { "query": "html" } },
        { "tool": render, "status": "completed", "input": input(0) },
        { "tool": "t3-code-thread_other.html_render", "status": "completed", "input": input(1) },
        { "tool": render, "status": "completed", "input": input(1) },
    ] });
    let result = result(&returned.to_string(), metadata);
    harness.tool("call-execute", "execute", json!({ "code": "<script>" }));
    for _ in 0..2 {
        harness.session.emit_tool(
            &harness.state,
            &harness.turn,
            "call-execute",
            WorkStatus::Completed,
            Some(&result),
        );
    }
    let events = harness.events().await;
    let shown: Vec<String> = turn_items(&events, "dynamic_tool")
        .iter()
        .filter_map(|item| {
            html_render_from_tool_item(item["toolName"].as_str(), item.get("output"))
        })
        .map(|page| page.title)
        .collect();
    assert_eq!(shown, ["Orbits", "Scale", "Orbits"]);
}

// TS: "shows send_to_user messages a Code Mode script sends without returning them"
#[tokio::test]
async fn shows_the_messages_a_script_sends_in_their_order() {
    let harness = Harness::quiet().await;
    let messages = ["First mid-turn note", "Second mid-turn note"];
    let send = format!("{MCP_SERVER}.send_to_user");
    let mut calls = Vec::new();
    for message in messages {
        let (input, output) = (
            json!({ "message": message }),
            json!({ "sentMessage": message }),
        );
        harness.session.mcp_sessions.record_tool_result(
            THREAD,
            "send_to_user",
            &input,
            &output,
            None,
            None,
        );
        calls.push(json!({ "tool": send, "status": "completed", "input": input }));
    }
    let inner = json!({ "sentMessage": messages[1], "note": "keep" }).to_string();
    let output = json!({
        "content": [{ "type": "text", "text": inner }],
        "structuredContent": { "sentMessage": messages[1] },
    });
    let mut result = result(&output.to_string(), json!({ "toolCalls": calls }));
    result.files =
        vec![json!({ "uri": "data:image/png;base64,iVBORw0KGgo=", "mime": "image/png" })];
    harness.tool("call-send", "execute", json!({ "code": "<script>" }));
    harness.session.emit_tool(
        &harness.state,
        &harness.turn,
        "call-send",
        WorkStatus::Completed,
        Some(&result),
    );
    let items = turn_items(&harness.events().await, "dynamic_tool");
    let shown: Vec<String> = items
        .iter()
        .filter_map(|item| {
            sent_message_from_tool_item(item["toolName"].as_str(), item.get("output"))
        })
        .collect();
    assert_eq!(shown, messages);
    let script = items[0]["output"].to_string();
    assert_eq!(items[0]["toolName"], "execute");
    assert!(script.contains("keep") && script.contains("iVBORw0KGgo="));
}

// TS: "stores a shell command that exits non-zero as failed"
#[tokio::test]
async fn stores_a_shell_command_that_exits_non_zero_as_failed() {
    let harness = Harness::quiet().await;
    harness.tool("call-exit", "shell", json!({ "command": "vp test" }));
    let result = result("1 failed", json!({ "exit": 1 }));
    harness.session.emit_tool(
        &harness.state,
        &harness.turn,
        "call-exit",
        WorkStatus::Completed,
        Some(&result),
    );
    let events = harness.events().await;
    let item = &turn_items(&events, "command_execution")[0];
    assert_eq!(item["status"], "failed");
    assert_eq!(item["exitCode"], 1);
    assert_eq!(rows(&events, "node.updated", "node")[0]["status"], "failed");
}

// TS: "keeps the answer and shows a shell report delivered into the turn after it"
#[tokio::test]
async fn keeps_the_answer_and_shows_a_report_delivered_after_it() {
    let harness = Harness::quiet().await;
    say(&harness, "msg_answer", "The answer.");
    let report = BackgroundWorkReport {
        kind: "command".to_owned(),
        label: Some("sleep 1".to_owned()),
        child_thread_id: None,
        exit_code: Some(0),
        outcome: NotificationOutcome::Completed,
    };
    let (state, turn) = (&harness.state, &harness.turn);
    harness
        .session
        .emit_delivered_report(state, turn, "msg_report", &report);
    assert!(turn.fields().closing_text.is_none());
    let events = harness.events().await;
    let answers = turn_items(&events, "assistant_message");
    assert_eq!(answers.len(), 2);
    assert_eq!(answers[0].get("phase"), None);
    assert_eq!(answers[1]["phase"], "final_answer");
    assert_eq!(answers[1]["text"], "The answer.");
    let notification = &turn_items(&events, "notification")[0];
    assert_eq!(notification["nodeId"], "node:root");
    assert_eq!(notification["outcome"], "completed");
}

// TS: "drops context usage carried over from before a completed compaction"
#[tokio::test]
async fn drops_the_context_usage_from_before_a_completed_compaction() {
    let harness = Harness::quiet().await;
    harness.state.fields().provider_thread["contextUsage"] = json!({ "usedTokens": 9 });
    let compaction = Compaction {
        native_id: "msg_compaction".to_owned(),
        started_at: now_iso(),
    };
    harness.turn.fields().compaction = Some(compaction);
    let (state, turn) = (&harness.state, &harness.turn);
    let session = &harness.session;
    session.emit_compaction(state, turn, WorkStatus::Running, None);
    session.emit_compaction(state, turn, WorkStatus::Completed, Some("Summary"));
    assert!(turn.fields().compaction.is_none());
    let events = harness.events().await;
    let items = turn_items(&events, "compaction");
    assert_eq!(items[0]["title"], "Compacting context");
    assert_eq!(items[1]["title"], "Context compacted");
    assert_eq!(items[1]["summary"], "Summary");
    let threads = rows(&events, "provider_thread.updated", "providerThread");
    assert_eq!(threads.len(), 1);
    assert_eq!(threads[0]["contextUsage"], Value::Null);
}

// TS: "replaces a provider retry with the error that failed the turn"
#[tokio::test]
async fn replaces_a_provider_retry_with_the_error_that_failed_the_turn() {
    let harness = Harness::quiet().await;
    let error = json!({ "type": "provider.rate-limit", "message": "Slow down", "status": 429 });
    let data = json!({ "attempt": 2, "error": error });
    harness
        .session
        .update_retry(&harness.state, &harness.turn, &data, 1500.7);
    finish(&harness, &failed("Out of retries"));
    let events = harness.events().await;
    let errors = turn_items(&events, "error");
    assert_eq!(errors.len(), 2);
    assert_eq!(errors[0]["id"], errors[1]["id"]);
    assert_eq!(errors[0]["status"], "running");
    assert_eq!(errors[0]["failure"]["class"], "usage_limit");
    let retry = json!({ "attempt": 1, "maxAttempts": null, "retryDelayMs": 1500 });
    assert_eq!(errors[0]["retry"], retry);
    assert_eq!(errors[1]["status"], "failed");
    assert_eq!(errors[1]["failure"]["message"], "Out of retries");
    let terminal = events.last().unwrap();
    assert_eq!(terminal["type"], "turn.terminal");
    assert_eq!(terminal["status"], "failed");
    assert_eq!(terminal["failureItemOrdinal"], errors[1]["ordinal"]);
    assert_eq!(terminal["retry"], retry);
}

fn step_usage(harness: &Harness) {
    let mut fields = harness.turn.fields();
    fields.steps = 1;
    fields.models = vec!["opencode/big-pickle".to_owned()];
    fields.usage.input = 160.0;
    fields.usage.cached = 40.0;
    fields.usage.cache_write = 20.0;
    fields.usage.output = 5.0;
    fields.last_step = Some(Tokens {
        input: 100.0,
        output: 5.0,
        reasoning: 2.0,
        cache: CacheTokens {
            read: 40.0,
            write: 20.0,
        },
    });
}

// TS: "reports cache writes as cache creation, not only as input", "leaves models unknown when a
// step ends without a seen start", and "reports each directory's own limit for a model its project
// config changed"
#[tokio::test]
async fn reports_the_usage_and_the_window_of_the_turns_directory() {
    let harness = Harness::start("2.2.6", "full-access", |request| {
        let mut model = model_info("opencode", "big-pickle");
        if request.target.contains("other") {
            model["limit"]["input"] = json!(1000);
        }
        located(json!([model]))
    })
    .await;
    let session = &harness.session;
    session.read_models_once(Some(DIRECTORY)).await;
    session.read_models_once(Some("/work/other")).await;
    let model = "opencode/big-pickle";
    assert_eq!(session.window_of(Some("/work/other"), model), Some(1000));
    step_usage(&harness);
    harness.turn.fields().started_steps = 1;
    finish(&harness, &TurnTerminal::Completed);
    let turns = rows(
        &harness.events().await,
        "provider_turn.updated",
        "providerTurn",
    );
    let mut usage = turns[0]["tokenUsage"].clone();
    usage["updatedAt"].take();
    assert_eq!(
        usage,
        json!({
            "usedTokens": 165,
            "maxTokens": 200_000,
            "inputTokens": 160,
            "cachedInputTokens": 40,
            "outputTokens": 5,
            "reasoningOutputTokens": 2,
            "updatedAt": null,
        })
    );
    assert_eq!(
        turns[0]["turnTokenUsage"],
        json!({
            "models": [model],
            "usageScope": "main_agent",
            "usageStatus": "complete",
            "inputTokens": 160,
            "cachedInputTokens": 40,
            "cacheCreationTokens": 20,
            "outputTokens": 5,
            "reasoningTokens": 0,
            "hasSubagents": false,
        })
    );

    let unseen = Harness::quiet().await;
    step_usage(&unseen);
    finish(&unseen, &TurnTerminal::Completed);
    let turns = rows(
        &unseen.events().await,
        "provider_turn.updated",
        "providerTurn",
    );
    assert_eq!(turns[0]["turnTokenUsage"].get("models"), None);
}

// TS: "reads the agents again while a fresh server still lists none", and the rules of "allows a
// thread's other folders, except ones whose path would match siblings"
#[tokio::test]
async fn reads_the_agents_again_while_a_fresh_server_lists_none() {
    let asked = AtomicUsize::new(0);
    let harness = Harness::start("2.2.6", "approval-required", move |request| {
        if request.method == "PATCH" {
            return (204, Value::Null);
        }
        if asked.fetch_add(1, Ordering::SeqCst) < 2 {
            return located(json!([]));
        }
        let allowed = |action: &str, resource: &str| {
            json!({ "action": action, "resource": resource, "effect": "allow" })
        };
        located(json!([{
            "id": "build",
            "name": "build",
            "request": { "settings": {}, "headers": {}, "body": {} },
            "mode": "primary",
            "hidden": false,
            "permissions": [allowed("*", "*"), allowed("edit", "/plans/*")],
        }]))
    })
    .await;
    let mut policy = harness.session.input.runtime_policy.clone();
    let workspace = json!({ "folders": [], "extraRoots": ["/tmp/shared/", "/tmp/a*b"] });
    policy.workspace = Some(serde_json::from_value(workspace).unwrap());
    let (session, state) = (&harness.session, &harness.state);
    session.write_rules(state, policy.clone()).await.unwrap();
    session.write_rules(state, policy).await.unwrap();
    let mut requests = harness.requests;
    requests.close();
    let mut updates = Vec::new();
    while let Some(request) = requests.recv().await {
        if request.method == "PATCH" {
            assert_eq!(request.target, format!("/api/session/{SESSION}"));
            updates.push(request.body);
        }
    }
    let rule = |action: &str, resource: &str, effect: &str| json!({ "action": action, "resource": resource, "effect": effect });
    assert_eq!(
        updates,
        [json!({ "permissions": [
            rule("shell", "*", "ask"),
            rule("edit", "*", "ask"),
            rule("external_directory", "*", "ask"),
            rule("external_directory", "/tmp/shared/*", "allow"),
            rule("edit", "/plans/*", "allow"),
            rule("t3-code-*", "*", "deny"),
            rule(&format!("{MCP_SERVER}_*"), "*", "allow"),
        ] })]
    );
}

fn shell_info(status: &str, exit: Option<i64>) -> Value {
    let mut info = json!({
        "id": "sh_1",
        "status": status,
        "command": "sleep 1",
        "cwd": DIRECTORY,
        "shell": "sh",
        "file": "/tmp/out",
        "metadata": { "sessionID": SESSION },
        "time": { "started": 1000 },
    });
    if let Some(exit) = exit {
        info["exit"] = json!(exit);
    }
    info
}

fn shell_answer(target: &str, info: &Value) -> (u16, Value) {
    if target.starts_with("/api/shell?") {
        return located(json!([shell_info("running", None)]));
    }
    if target.contains("/output?") {
        let page = json!({ "output": "done\n", "cursor": 5, "size": 5, "truncated": false });
        return located(page);
    }
    if info.is_null() {
        let gone = json!({ "_tag": "ShellNotFoundError", "id": "sh_1", "message": "gone" });
        return (404, gone);
    }
    located(info.clone())
}

// The outcomes a recovered shell can have, of TS: "recovers …" shell cases
#[tokio::test]
async fn recovers_a_shell_with_the_state_the_server_reports() {
    for (info, status, exit) in [
        (shell_info("running", None), "running", Value::Null),
        (shell_info("exited", Some(0)), "completed", json!(0)),
        (shell_info("exited", Some(2)), "failed", json!(2)),
        (shell_info("killed", None), "interrupted", Value::Null),
        (Value::Null, "interrupted", Value::Null),
    ] {
        let answered = info.clone();
        let harness = Harness::start("2.2.1", "full-access", move |request| {
            shell_answer(&request.target, &answered)
        })
        .await;
        harness.state.fields().active = None;
        harness.state.fields().provider_thread["lastRunOrdinal"] = json!(3);
        let recovered = harness.session.recover_shells(&harness.state).await;
        recovered.unwrap();
        assert_eq!(
            harness.session.shells().len(),
            usize::from(status == "running")
        );
        let events = harness.events().await;
        let items = turn_items(&events, "command_execution");
        assert_eq!(items.len(), 1, "{status}");
        assert_eq!(items[0]["status"], status);
        assert_eq!(items[0]["exitCode"], exit);
        assert_eq!(items[0]["input"], "sleep 1");
        let run_id = items[0]["runId"].as_str().unwrap();
        assert!(run_id.ends_with(":3"), "{run_id}");
        let scoped = events
            .iter()
            .find(|event| event["type"] == "turn_item.updated");
        assert_eq!(scoped.unwrap()["sessionScoped"], true);
        let threads = rows(&events, "provider_thread.updated", "providerThread");
        let tasks = &threads.last().unwrap()["pendingBackgroundTasks"];
        if status == "running" {
            assert_eq!(tasks[0]["taskId"], "sh_1");
            assert_eq!(tasks[0]["kind"], "command");
        } else {
            assert_eq!(*tasks, json!([]));
        }
    }
}

#[tokio::test]
async fn a_shell_that_cannot_be_read_stays_running() {
    let harness = Harness::start("2.2.1", "full-access", |request| {
        if request.target.starts_with("/api/shell?") {
            return located(json!([shell_info("running", None)]));
        }
        (500, Value::Null)
    })
    .await;
    let recovered = harness.session.recover_shells(&harness.state).await;
    recovered.unwrap();
    assert!(harness.session.shell("sh_1").unwrap().fields().running);
    let items = turn_items(&harness.events().await, "command_execution");
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["status"], "running");
}

fn track_shell(harness: &Harness) {
    let shell = TrackedShell {
        state: Arc::clone(&harness.state),
        launch: Some(ShellLaunch {
            turn: Arc::clone(&harness.turn),
            tool_id: "call-shell".to_owned(),
            tool: Tool {
                name: "shell".to_owned(),
                input: json!({ "command": "sleep 1" }),
            },
        }),
        command: "sleep 1".to_owned(),
        recovered_run_id: None,
        fields: std::sync::Mutex::new(TrackedShellFields {
            running: true,
            ..TrackedShellFields::default()
        }),
    };
    let mut state = harness.session.state();
    state.shells.insert("sh_1", Arc::new(shell));
}

#[tokio::test]
async fn stopping_a_shell_keeps_its_output_and_a_refusal_keeps_it_running() {
    for refused in [false, true] {
        let harness = Harness::start("2.2.6", "full-access", move |request| {
            match (request.method.as_str(), refused) {
                ("DELETE", true) => (500, Value::Null),
                ("DELETE", false) => (204, Value::Null),
                _ => shell_answer(&request.target, &Value::Null),
            }
        })
        .await;
        track_shell(&harness);
        let stopped = harness.session.stop_shell("sh_1").await;
        assert_eq!(stopped.is_err(), refused);
        if refused {
            let shell = harness.session.shell("sh_1").unwrap();
            let fields = shell.fields();
            assert!(fields.running && !fields.stopping);
            continue;
        }
        assert!(harness.session.shell("sh_1").is_none());
        assert!(harness.state.fields().stopped_children.contains("sh_1"));
        let items = turn_items(&harness.events().await, "command_execution");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["status"], "interrupted");
        assert_eq!(items[0]["output"], "done\n");
    }
}

fn announce(harness: &Harness, child_id: &str) {
    let info = json!({
        "title": "Explore",
        "agent": "explore",
        "model": { "providerID": "opencode", "id": "small" },
        "permissions": [],
    });
    let mut state = harness.session.state();
    state.announced.insert(child_id.to_owned(), info);
}

// TS: "settles every call that joined a running subagent with its one report" up to the report,
// and "settles the background call a foreground call joined to a failed child"
#[tokio::test]
async fn a_failed_child_settles_every_call_that_joined_it() {
    let harness = Harness::quiet().await;
    let session = &harness.session;
    let (first, second) = (harness.call("call-1", true), harness.call("call-2", false));
    announce(&harness, "ses_child");
    session.attach_child(&first, "ses_child").await;
    let child = session.thread("ses_child").unwrap();
    session.start_child_turn(&child);
    announce(&harness, "ses_child");
    session.attach_child(&second, "ses_child").await;
    assert_eq!(first.fields().run, Some(1));
    assert_eq!(second.fields().run, Some(1));
    session.finish_turn(&child, &failed("Child broke"), ThreadDisposition::Reusable);
    for call in [&first, &second] {
        assert_eq!(call.fields().status, CallStatus::Failed);
    }
    assert_eq!(first.fields().result.as_deref(), Some("Child broke"));
    assert!(harness.state.fields().calls.is_empty());
    let events = harness.events().await;
    let created = rows(&events, "app_thread.created", "appThread");
    assert_eq!(created[0]["title"], "Explore");
    let prompts = turn_items(&events, "user_message");
    assert_eq!(prompts[0]["text"], "Look around");
    let subagents = rows(&events, "subagent.updated", "subagent");
    assert_eq!(subagents[0]["model"], "opencode/small");
    assert!(events.iter().all(|event| event["type"] != "turn.terminal"));
}

// TS: "keeps background subagents running when a turn is interrupted to restart it"
#[tokio::test]
async fn an_interrupted_turn_keeps_its_background_subagents() {
    let harness = Harness::quiet().await;
    let background = harness.call("call-background", true);
    let foreground = harness.call("call-foreground", false);
    finish(&harness, &TurnTerminal::Interrupted);
    assert_eq!(background.fields().status, CallStatus::Running);
    assert_eq!(foreground.fields().status, CallStatus::Interrupted);
    assert!(harness.session.has_background(&harness.state));
    let events = harness.events().await;
    let terminal = events.last().unwrap();
    assert_eq!(terminal["status"], "interrupted");
    let threads = events.iter().rev();
    let mut threads = threads.filter(|event| event["type"] == "provider_thread.updated");
    assert_eq!(threads.next().unwrap()["pendingBackgroundWork"], true);
}

#[tokio::test]
async fn an_older_goal_answer_does_not_replace_a_newer_goal() {
    let harness = Harness::start("2.2.6", "full-access", |_| {
        let goal = json!({ "objective": "Ship", "status": "active", "rounds": 2 });
        (200, json!({ "output": goal }))
    })
    .await;
    let (session, state) = (&harness.session, &harness.state);
    assert!(session.read_goal(state).await.unwrap());
    assert!(session.goal_holds_turn(state));
    let read = session.read_goal(state);
    let permit = session.lock.lock().await;
    let read = tokio::spawn(read);
    let mut requests = harness.requests;
    requests.recv().await.unwrap();
    requests.recv().await.unwrap();
    session.update_goal(state, None);
    drop(permit);
    assert!(!read.await.unwrap().unwrap());
    assert!(!session.goal_holds_turn(state));
}
