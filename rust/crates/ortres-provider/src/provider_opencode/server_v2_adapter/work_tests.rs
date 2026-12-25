//! Cases of `OpenCode2AdapterV2.test.ts` on tools, images, failures, retries, usage, shells and
//! subagents, played through an open session.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::recovery_tests::shell_ask;
use super::replay_support::*;
use super::{OPENCODE_PROVIDER, now_iso};
use crate::provider_acp::server_adapter::compact_tool_output::html_render_from_tool_item;
use crate::provider_core::server_id_allocator::{IdAllocatorV2, derive};
use crate::provider_core::server_provider_adapter::ProviderAdapterV2SessionRuntime as _;
use crate::provider_opencode::server_tool_items::sent_message_from_tool_item;
use crate::server_mcp_provider_sessions::HtmlRenderReference;
use crate::tool_output::tool_output_images;

const MIDDLE: &str = "ses_middle0000000000000000000";
const DEEP: &str = "ses_grandchild00000000000000";
const OTHER: &str = "ses_other00000000000000000000";
const ASSISTANT: &str = "msg_0eb735d5b001oAFVeY5jz3WD4Z";
const MCP_SERVER: &str = "t3-code-c26f2f1fb6fbbcc2";
const PNG: &str = "iVBORw0KGgo=";

fn all(parts: impl IntoIterator<Item = Vec<Entry>>) -> Vec<Entry> {
    parts.into_iter().flatten().collect()
}

fn with(mut base: Value, extra: Value) -> Value {
    let extra = extra.as_object().unwrap().clone();
    base.as_object_mut().unwrap().extend(extra);
    base
}

fn tool_of(session_id: &str, id: &str, extra: Value) -> Value {
    let tool = json!({ "sessionID": session_id, "assistantMessageID": "msg_assistant", "id": id });
    with(tool, extra)
}

/// An event of the second version of its type.
fn event_v2(kind: &str, data: Value) -> Entry {
    match event(kind, data) {
        Entry::Event { mut event, label } => {
            event["durable"]["version"] = json!(2);
            Entry::Event { event, label }
        }
        entry => entry,
    }
}

fn launched(session_id: &str, id: &str, name: &str, input: Value) -> Vec<Entry> {
    let started = tool_of(session_id, id, json!({ "name": name }));
    let called = json!({ "name": name, "input": input, "executed": false });
    vec![
        event("session.tool.input.started", started),
        event("session.tool.called", tool_of(session_id, id, called)),
    ]
}

fn returned(session_id: &str, id: &str, text: &str, metadata: Value) -> Entry {
    let content = json!([{ "type": "text", "text": text }]);
    let result = json!({ "content": content, "metadata": metadata, "executed": false });
    event_v2("session.tool.success", tool_of(session_id, id, result))
}

fn progress(session_id: &str, id: &str, child: &str) -> Entry {
    let metadata = json!({ "sessionID": child, "status": "running" });
    let data = tool_of(session_id, id, json!({ "metadata": metadata }));
    event("session.tool.progress", data)
}

fn failed_with(session_id: &str, error: Value) -> Entry {
    let data = json!({ "sessionID": session_id, "error": error });
    event("session.execution.failed", data)
}

fn succeeded() -> Vec<Entry> {
    vec![execution(SESSION, "succeeded")]
}

fn output(answer: Value) -> Vec<Entry> {
    vec![asked("shell.output"), reply("shell.output", answer)]
}

fn page(text: &str, cursor: u64) -> Value {
    located(json!({ "output": text, "cursor": cursor, "size": cursor, "truncated": false }))
}

fn removed(id: &str) -> Vec<Entry> {
    vec![
        out("shell.remove", json!({ "id": id })),
        reply("shell.remove", Value::Null),
    ]
}

fn exited(id: &str, exit: i64) -> Entry {
    let data = json!({ "id": id, "exit": exit, "status": "exited" });
    event("shell.exited", data)
}

fn items(events: &[Value], native_id: &str) -> Vec<Value> {
    rows(events, "turn_item.updated")
        .into_iter()
        .map(|mut event| event["turnItem"].take())
        .filter(|item| {
            let id = item["nativeItemRef"]["nativeId"].as_str();
            id.is_some_and(|id| id.ends_with(native_id))
        })
        .collect()
}

fn of_type(events: &[Value], item_type: &str) -> Vec<Value> {
    rows(events, "turn_item.updated")
        .into_iter()
        .map(|mut event| event["turnItem"].take())
        .filter(|item| item["type"] == item_type)
        .collect()
}

fn statuses_of(items: &[Value]) -> Vec<&str> {
    let statuses = items.iter().map(|item| item["status"].as_str().unwrap());
    statuses.collect()
}

fn images(item: &Value) -> Vec<(String, String)> {
    let images = tool_output_images(&item["output"]).into_iter();
    images
        .map(|image| (image.mime_type, image.data.unwrap()))
        .collect()
}

fn png() -> Vec<(String, String)> {
    vec![("image/png".to_owned(), PNG.to_owned())]
}

/// The last thread update of the session under test.
fn root_thread(events: &[Value]) -> Option<Value> {
    let mut threads = rows(events, "provider_thread.updated");
    threads.retain(|event| event["providerThread"]["nativeThreadRef"]["nativeId"] == SESSION);
    threads.pop()
}

fn lists(events: &[Value], task_id: &str) -> bool {
    let threads = rows(events, "provider_thread.updated");
    threads.iter().any(|event| {
        let tasks = event["providerThread"]["pendingBackgroundTasks"].as_array();
        tasks.is_some_and(|tasks| tasks.iter().any(|task| task["taskId"] == task_id))
    })
}

fn roster_empty(events: &[Value]) -> bool {
    root_thread(events)
        .is_some_and(|event| event["providerThread"]["pendingBackgroundTasks"] == json!([]))
}

/// Status and result of each subagent call, by the end of its native id.
fn calls(events: &[Value]) -> HashMap<String, (String, Value)> {
    let subagents = rows(events, "subagent.updated").into_iter();
    subagents
        .map(|mut event| {
            let subagent = event["subagent"].take();
            let id = subagent["nativeTaskRef"]["nativeId"].as_str().unwrap();
            let status = subagent["status"].as_str().unwrap().to_owned();
            (id.to_owned(), (status, subagent["result"].clone()))
        })
        .collect()
}

fn child_turns(events: &[Value], child: &str) -> Vec<(String, String)> {
    let prefix = format!("{child}:turn:");
    let turns = rows(events, "provider_turn.updated").into_iter();
    turns
        .filter_map(|event| {
            let turn = &event["providerTurn"];
            let id = turn["nativeTurnRef"]["nativeId"].as_str()?;
            let number = id.strip_prefix(&prefix)?;
            Some((number.to_owned(), turn["status"].as_str()?.to_owned()))
        })
        .collect()
}

async fn play(entries: Vec<Entry>) -> Vec<Value> {
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    let events = run.ended(1).await;
    run.finish().await;
    events
}

fn resumed_with(version: &str, inventory: Vec<Entry>, entries: Vec<Entry>) -> Vec<Entry> {
    let goal = if version == "2.2.6" {
        vec![
            asked("rpc.call"),
            reply("rpc.call", json!({ "output": null })),
        ]
    } else {
        Vec::new()
    };
    let head = all([opening(), loaded(SESSION), goal, inventory]);
    all([head, with_instructions(entries)])
}

async fn stop_shell(run: &Run, thread: &Value, id: &str) {
    let stop = json!({ "providerThread": thread, "taskId": id });
    let stopped = run.runtime.stop_task(input(stop)).unwrap();
    run.answer(stopped).await.unwrap();
}

async fn await_tasks(run: &Run, thread: &Value, ids: &[&str], awaited: bool) -> Vec<String> {
    let input = input(json!({ "providerThread": thread, "taskIds": ids, "awaited": awaited }));
    let matched = run.runtime.await_background_tasks(input).unwrap();
    run.answer(matched).await.unwrap().matched
}

// TS: "drops context usage carried over from before a completed compaction"
#[tokio::test]
async fn drops_the_context_usage_from_before_a_compaction() {
    let step = json!({
        "sessionID": SESSION,
        "assistantMessageID": ASSISTANT,
        "finish": "stop",
        "cost": 0,
        "tokens": tokens(150_000, 40, 0, 0),
    });
    let started = json!({ "sessionID": SESSION, "reason": "manual", "recent": "" });
    let ended = with(started.clone(), json!({ "text": "Summary" }));
    let compacted = vec![
        event("session.step.ended", step),
        event("session.compaction.started", started),
        event("session.compaction.ended", ended),
    ];
    let entries = resumed_with(
        "2.0.18",
        Vec::new(),
        all([prompted(), compacted, succeeded()]),
    );
    let run = Run::open(entries, Options::default()).await;
    let used = json!({ "usedTokens": 150_000, "maxTokens": 160_000 });
    let thread = with(provider_thread(), json!({ "contextUsage": used }));
    let thread = run.resume(thread, policy(false)).await;
    assert_eq!(thread["contextUsage"]["usedTokens"], 150_000);
    run.start(turn_input(&thread)).await.unwrap();
    let events = run.ended(1).await;
    let threads = rows(&events, "provider_thread.updated");
    assert_eq!(
        threads.last().unwrap()["providerThread"]["contextUsage"],
        Value::Null
    );
    let turns = settled_turns(&events);
    assert_eq!(turns.last().unwrap().get("tokenUsage"), None);
    run.finish().await;
}

fn failure_of(error: &Value, class: &str, retryable: Value) -> Value {
    json!({
        "class": class,
        "code": error["type"],
        "message": error["message"],
        "retryable": retryable,
    })
}

// TS: "classifies a %s execution failure as %s" and "classifies $name as $failureClass"
#[tokio::test]
async fn classifies_the_failure_of_an_execution_and_of_its_retry() {
    let go_limit = json!({
        "type": "error",
        "error": { "type": "GoUsageLimitError", "message": "Subscription quota exceeded." },
    });
    for (class, error) in [
        (
            "usage_limit",
            json!({ "type": "provider.quota", "message": "Provider rejected the request" }),
        ),
        (
            "usage_limit",
            json!({ "type": "provider.rate-limit", "message": "Provider rejected the request" }),
        ),
        (
            "provider_error",
            json!({ "type": "provider", "message": "Provider rejected the request" }),
        ),
        (
            "provider_error",
            json!({
                "type": "provider.quota",
                "message": "Upstream request failed: Insufficient account funds",
                "status": 402,
            }),
        ),
        (
            "usage_limit",
            json!({
                "type": "provider.quota",
                "message": "Subscription quota exceeded.",
                "status": 429,
                "response": { "body": go_limit.to_string() },
            }),
        ),
        (
            "usage_limit",
            json!({
                "type": "provider.quota",
                "message": "Upstream request failed: Account budget exceeded",
                "status": 429,
            }),
        ),
        (
            "usage_limit",
            json!({
                "type": "provider.rate-limit",
                "message": "Rate limit exceeded: free-models-per-min.",
                "status": 429,
            }),
        ),
        (
            "usage_limit",
            json!({
                "type": "provider.unknown",
                "message": "You've hit your session limit · resets 5:20pm (Europe/Berlin)",
            }),
        ),
        (
            "provider_error",
            json!({
                "type": "provider.unknown",
                "message": "Request failed. Resets at 2026-11-02T20:00:00Z.",
            }),
        ),
    ] {
        let retry = retry_scheduled(2, 2_000, &error);
        let entries = all([prompted(), vec![retry, failed_with(SESSION, error.clone())]]);
        let events = play(entries).await;
        let first = &of_type(&events, "error")[0];
        assert_eq!(first["status"], "running");
        assert_eq!(first["failure"], failure_of(&error, class, json!(true)));
        let ended = events.last().unwrap();
        assert_eq!(ended["status"], "failed");
        assert_eq!(ended["failure"], failure_of(&error, class, Value::Null));
    }
}

// TS: "classifies a Claude weekly limit as a usage limit that resets at its reported time"
#[tokio::test]
async fn a_claude_weekly_limit_resets_at_its_reported_time() {
    let error = json!({
        "type": "provider.unknown",
        "message": "You've hit your weekly limit · resets 9pm (Europe/Paris) Resets at 2026-11-02T20:00:00.000Z.",
    });
    let events = play(all([prompted(), vec![failed_with(SESSION, error.clone())]])).await;
    let ended = events.last().unwrap();
    assert_eq!(ended["status"], "failed");
    let reset = json!({ "resetAt": "2026-11-02T20:00:00.000Z" });
    let expected = with(failure_of(&error, "usage_limit", Value::Null), reset);
    assert_eq!(ended["failure"], expected);
}

fn retry_scheduled(attempt: u64, delay_ms: u64, error: &Value) -> Entry {
    let data = json!({
        "sessionID": SESSION,
        "assistantMessageID": ASSISTANT,
        "attempt": attempt,
        "at": 1 + delay_ms,
        "error": error,
    });
    event("session.retry.scheduled", data)
}

fn rate_limited() -> Value {
    json!({
        "type": "provider.rate-limit",
        "message": "Rate limit exceeded: free-models-per-min.",
        "status": 429,
    })
}

fn retry_of(attempt: u64, delay_ms: u64) -> Value {
    json!({ "attempt": attempt, "maxAttempts": null, "retryDelayMs": delay_ms })
}

// TS: "recovers a provider retry at the provider's first output" and "stops a provider retry when
// the user stops the turn"
#[tokio::test]
async fn a_provider_retry_recovers_or_stops_with_the_turn() {
    let text = json!({ "sessionID": SESSION, "assistantMessageID": ASSISTANT, "ordinal": 0 });
    let recovered = vec![
        event("session.text.started", text),
        text_ended(SESSION, ASSISTANT, "DONE"),
        execution(SESSION, "succeeded"),
    ];
    let stopped = json!({ "sessionID": SESSION, "reason": "user" });
    let stopped = vec![event("session.execution.interrupted", stopped)];
    for (after, expected, ended, title) in [
        (
            recovered,
            vec![
                "error:running",
                "error:completed",
                "assistant_message:completed",
            ],
            "completed",
            "Provider recovered",
        ),
        (
            stopped,
            vec!["error:running", "error:interrupted"],
            "interrupted",
            "Provider retry stopped",
        ),
    ] {
        let started = vec![
            execution(SESSION, "started"),
            retry_scheduled(2, 2_000, &rate_limited()),
        ];
        let events = play(all([prompted(), started, after])).await;
        let shown: Vec<String> = rows(&events, "turn_item.updated")
            .iter()
            .map(|event| {
                let item = &event["turnItem"];
                let (kind, status) = (item["type"].as_str(), item["status"].as_str());
                format!("{}:{}", kind.unwrap(), status.unwrap())
            })
            .collect();
        assert_eq!(shown, expected);
        let errors = of_type(&events, "error");
        assert_eq!(errors[0]["title"], "Provider retry");
        assert_eq!(errors[1]["title"], title);
        for error in &errors {
            assert_eq!(error["id"], errors[0]["id"]);
            let failure = failure_of(&rate_limited(), "usage_limit", json!(true));
            assert_eq!(error["failure"], failure);
            assert_eq!(error["retry"], retry_of(1, 2_000));
        }
        let terminal = events.last().unwrap();
        assert_eq!(terminal["status"], ended);
        assert_eq!(terminal["failure"], Value::Null);
    }
}

fn tokens(input: u64, output: u64, read: u64, write: u64) -> Value {
    json!({
        "input": input,
        "output": output,
        "reasoning": 0,
        "cache": { "read": read, "write": write },
    })
}

fn step_started(id: &str) -> Entry {
    let data = json!({
        "sessionID": SESSION,
        "assistantMessageID": id,
        "agent": "build",
        "model": { "id": "big-pickle", "providerID": "opencode", "variant": "default" },
        "started": 1,
    });
    event("session.step.started", data)
}

fn step_ended(id: &str, tokens: Value) -> Entry {
    let data = json!({
        "sessionID": SESSION,
        "assistantMessageID": id,
        "finish": "stop",
        "cost": 0,
        "tokens": tokens,
    });
    event("session.step.ended", data)
}

// TS: "replaces a provider retry with the error that failed the turn"
#[tokio::test]
async fn the_error_that_failed_the_turn_replaces_its_retry() {
    let error = rate_limited();
    let step_failed = json!({
        "sessionID": SESSION,
        "assistantMessageID": ASSISTANT,
        "error": error,
    });
    let attempts = vec![
        execution(SESSION, "started"),
        step_started(ASSISTANT),
        retry_scheduled(2, 2_000, &error),
        gated(step_started(ASSISTANT), "second retry"),
        retry_scheduled(3, 4_000, &error),
        step_started(ASSISTANT),
        event("session.step.failed", step_failed),
        failed_with(SESSION, error.clone()),
    ];
    let entries = all([prompted(), attempts]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.until(|events| !of_type(events, "error").is_empty())
        .await;
    let shown_at = now_iso();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let released_at = now_iso();
    run.release("second retry");
    let events = run.ended(1).await;
    run.finish().await;
    let errors = of_type(&events, "error");
    let retrying = failure_of(&error, "usage_limit", json!(true));
    let failed = failure_of(&error, "usage_limit", Value::Null);
    let expected = [
        ("running", "Provider retry", &retrying, retry_of(1, 2_000)),
        ("running", "Provider retry", &retrying, retry_of(2, 4_000)),
        ("failed", "Usage limit reached", &failed, retry_of(2, 4_000)),
    ];
    assert_eq!(errors.len(), expected.len());
    for (row, (status, title, failure, retry)) in errors.iter().zip(expected) {
        assert_eq!(row["status"], status);
        assert_eq!(row["title"], title);
        assert_eq!(row["failure"], *failure);
        assert_eq!(row["retry"], retry);
        for key in ["id", "startedAt", "ordinal"] {
            assert_eq!(row[key], errors[0][key]);
        }
    }
    // The row keeps the start of the first retry through the wait for the second.
    assert!(errors[0]["startedAt"].as_str().unwrap() <= shown_at.as_str());
    assert!(shown_at < released_at);
    assert!(errors[2]["updatedAt"].as_str().unwrap() >= released_at.as_str());
    let terminal = events.last().unwrap();
    assert_eq!(terminal["status"], "failed");
    assert_eq!(terminal["failure"], failed);
    assert_eq!(terminal["failureItemOrdinal"], errors[0]["ordinal"]);
    assert_eq!(terminal["retry"], retry_of(2, 4_000));
    assert_eq!(terminal["retryStartedAt"], errors[0]["startedAt"]);
}

fn gap(running: bool, ended: bool, answer: Value) -> Vec<Entry> {
    let mut history = Vec::new();
    if ended {
        history.push(json!({
            "id": "msg_idle_gap",
            "time": { "created": 3 },
            "type": "idle",
            "outcome": "succeeded",
        }));
    }
    let assistant = json!({
        "id": "msg_assistant_gap",
        "time": { "created": 2 },
        "type": "assistant",
        "agent": "build",
        "model": { "id": "big-pickle", "providerID": "opencode", "variant": "default" },
        "content": [],
        "finish": "stop",
    });
    let mut assistant = with(assistant, answer);
    if assistant["finish"].is_null() {
        assistant.as_object_mut().unwrap().remove("finish");
    }
    history.push(assistant);
    history.push(json!({
        "id": PROMPT_ID,
        "time": { "created": 1 },
        "text": "hi",
        "type": "user",
    }));
    let page = json!({ "sessionID": SESSION, "order": "desc", "limit": "50" });
    let active_sessions = if running {
        active(&[SESSION])
    } else {
        active(&[])
    };
    all([
        vec![Entry::Exit, asked("event.subscribe")],
        active_sessions,
        messages(page, json!(history)),
    ])
}

fn prompt_recorded() -> Vec<Entry> {
    prompted_as(SESSION, PROMPT_ID)
}

// TS: "restores retry pending at reconnect" and "settles retry recovered during drop"
#[tokio::test]
async fn a_reconnect_restores_or_settles_a_retry() {
    for pending in [true, false] {
        let mut answer = json!({ "id": ASSISTANT, "finish": null });
        let mut before = vec![execution(SESSION, "started")];
        if pending {
            answer["retry"] = json!({ "attempt": 2, "at": 2_001, "error": rate_limited() });
        } else {
            before.push(retry_scheduled(2, 2_000, &rate_limited()));
            answer["content"] = json!([{ "type": "text", "text": "Recovered during the drop." }]);
        }
        let entries = all([
            prompt_recorded(),
            before,
            gap(true, false, answer),
            requests_of(SESSION, json!([shell_ask(SESSION)]), json!([])),
            vec![gated(execution(SESSION, "succeeded"), "finish")],
        ]);
        let (run, thread) = Run::resumed(entries, Options::supervised()).await;
        let mut turn = turn_input(&thread);
        turn["runtimePolicy"] = policy(true);
        run.start(turn).await.unwrap();
        run.reached("finish").await;
        run.release("finish");
        let mut seen = run.ended(1).await;
        // Reconciled requests follow backfill, before the terminal can settle the retry row.
        let reconciled = seen
            .iter()
            .position(|event| event["type"] == "runtime_request.updated");
        seen.truncate(reconciled.unwrap());
        let errors = of_type(&seen, "error");
        let titles: Vec<&Value> = errors.iter().map(|error| &error["title"]).collect();
        if pending {
            assert_eq!(statuses_of(&errors), ["running"]);
            assert_eq!(titles, ["Provider retry"]);
        } else {
            assert_eq!(statuses_of(&errors), ["running", "completed"]);
            assert_eq!(titles, ["Provider retry", "Provider recovered"]);
            assert!(answers(&seen).contains(&json!("Recovered during the drop.")));
        }
        for error in &errors {
            let failure = failure_of(&rate_limited(), "usage_limit", json!(true));
            assert_eq!(error["failure"], failure);
            assert_eq!(error["retry"]["attempt"], 1);
            for key in ["id", "startedAt", "ordinal"] {
                assert_eq!(error[key], errors[0][key]);
            }
        }
        run.finish().await;
    }
}

// TS: "leaves models unknown when a step ends without a seen start" and "reports cache writes as
// cache creation, not only as input"
#[tokio::test]
async fn reports_the_tokens_of_the_steps() {
    let unseen = all([
        prompted(),
        vec![
            step_started("msg_seen"),
            step_ended("msg_seen", tokens(10, 1, 0, 0)),
            step_ended("msg_unseen", tokens(10, 1, 0, 0)),
        ],
        succeeded(),
    ]);
    let turns = settled_turns(&play(unseen).await);
    let usage = &turns.last().unwrap()["turnTokenUsage"];
    assert_eq!(usage["usageStatus"], "complete");
    assert_eq!(usage["inputTokens"], 20);
    assert_eq!(usage["outputTokens"], 2);
    assert_eq!(usage.get("models"), None);

    let cached = vec![step_ended(ASSISTANT, tokens(1200, 40, 300, 2500))];
    let turns = settled_turns(&play(all([prompted(), cached, succeeded()])).await);
    let usage = &turns.last().unwrap()["turnTokenUsage"];
    assert_eq!(usage["inputTokens"], 1200 + 300 + 2500);
    assert_eq!(usage["cachedInputTokens"], 300);
    assert_eq!(usage["cacheCreationTokens"], 2500);
    assert_eq!(usage["outputTokens"], 40);
}

// TS: "ends a turn before re-reading a model list that never answers"
#[tokio::test]
async fn ends_a_turn_before_a_model_list_that_never_answers() {
    let models = |answer: Value| vec![asked("model.list"), reply("model.list", answer)];
    let entries = all([
        vec![asked("event.subscribe")],
        models(located(json!([]))),
        loaded(SESSION),
        with_instructions(all([prompted(), succeeded()])),
        models(json!("<hang>")),
    ]);
    let run = Run::open(entries, Options::default()).await;
    let thread = run.resume(provider_thread(), policy(false)).await;
    run.start(turn_input(&thread)).await.unwrap();
    assert_eq!(run.statuses(1).await, ["completed"]);
    run.finish().await;
}

// TS: "reports each directory's own limit for a model its project config changed"
#[tokio::test]
async fn reports_each_directorys_own_limit() {
    let custom = "/work/opencode2-custom";
    let mut models = directory_models(custom);
    if let Entry::Reply { data, .. } = &mut models[1] {
        data["data"][0]["limit"] = json!({ "context": 64000, "input": 48000, "output": 8000 });
    }
    let create = json!({
        "location": { "directory": custom },
        "model": { "providerID": "opencode", "id": "big-pickle" },
        "permissions": t3_rules(),
    });
    let location = json!({ "location": { "directory": custom } });
    let created = with(session_info(SESSION), location);
    let step = vec![step_ended(ASSISTANT, tokens(1200, 40, 0, 0))];
    let entries = all([
        opening(),
        models,
        vec![
            out("session.create", create),
            reply_data("session.create", created),
        ],
        with_instructions(all([prompted(), step, succeeded()])),
    ]);
    let run = Run::open(entries, Options::default()).await;
    let custom_policy = with(policy(false), json!({ "cwd": custom }));
    let ensured = run.runtime.ensure_thread(input(json!({
        "threadId": THREAD,
        "modelSelection": big_pickle(),
        "runtimePolicy": custom_policy,
    })));
    let thread = run.answer(ensured).await.unwrap();
    let options = json!([{ "id": "variant", "value": "default" }]);
    assert_eq!(
        thread["nativeMetadata"]["modelSelection"],
        with(big_pickle(), json!({ "options": options }))
    );
    let window = |cwd| {
        let model = input(big_pickle());
        run.runtime.get_model_context_window(&model, Some(cwd))
    };
    assert_eq!(window(WORK), Some(160_000));
    assert_eq!(window(custom), Some(48_000));
    let turn = with(
        turn_input(&thread),
        json!({ "runtimePolicy": custom_policy }),
    );
    run.start(turn).await.unwrap();
    let turns = settled_turns(&run.ended(1).await);
    assert_eq!(turns.last().unwrap()["tokenUsage"]["maxTokens"], 48_000);
    run.finish().await;
}

// TS: "keeps MCP %s as a dynamic tool through its lifecycle"
#[tokio::test]
async fn keeps_mcp_tools_as_dynamic_tools() {
    for (name, input, file) in [
        (
            "t3-code-web_delegate_task",
            json!({ "task": "Review", "mode": "wait" }),
            false,
        ),
        (
            "t3-code-web_html_preview",
            json!({ "html": "<p>Preview</p>" }),
            true,
        ),
        (
            "mcp__acme__edit_document",
            json!({ "html": "<p>Preview</p>" }),
            true,
        ),
    ] {
        let mut content = vec![json!({ "type": "text", "text": "Reviewed" })];
        if file {
            let uri = format!("data:image/png;base64,{PNG}");
            content.push(json!({ "type": "file", "uri": uri, "mime": "image/png" }));
        }
        let result = json!({ "content": content, "metadata": {}, "executed": true });
        let result = tool_of(SESSION, "call-wait", result);
        let events = play(all([
            prompted(),
            launched(SESSION, "call-wait", name, input.clone()),
            vec![event_v2("session.tool.success", result)],
            succeeded(),
        ]))
        .await;
        let items = items(&events, "call-wait");
        assert!(items.iter().all(|item| item["type"] == "dynamic_tool"));
        assert_eq!(statuses_of(&items), ["running", "running", "completed"]);
        assert_eq!(items[2]["toolName"], name);
        assert_eq!(items[2]["input"], input);
        assert_eq!(images(&items[2]), if file { png() } else { Vec::new() });
    }
}

fn image_notice(session_id: &str, job_id: &str, state: &str, path: &str, text: &str) -> Entry {
    let metadata = json!({
        "source": "experimental_image_generate",
        "jobID": job_id,
        "state": state,
        "path": path,
    });
    let payload = json!({ "description": "Image generation", "text": text, "metadata": metadata });
    let data = json!({
        "sessionID": session_id,
        "inboxID": format!("msg_image_{session_id}"),
        "item": { "type": "synthetic", "delivery": "steer", "payload": payload },
    });
    event("session.inbox.enqueued", data)
}

fn image_read(directory: &str) -> Vec<Entry> {
    let read = "GET /api/fs/read/image.png";
    vec![
        out(read, json!({ "location[directory]": directory })),
        reply(read, json!({ "imageBase64": PNG })),
    ]
}

// TS: "retains native image job %s after its launch returns"
#[tokio::test]
async fn keeps_an_image_job_until_its_outcome() {
    for (outcome, status) in [
        ("completed", "completed"),
        ("error", "failed"),
        ("cancelled", "interrupted"),
    ] {
        let mut text = "Image outcome retained".to_owned();
        if outcome == "completed" {
            text += ". Saved image: /work/opencode2/image.png (test/image).";
        }
        let path = "/work/opencode2/image";
        let job = json!({ "jobID": "image_test", "path": path, "model": "test/image" });
        let tool = "experimental_image_generate";
        let entries = all([
            prompted(),
            launched(SESSION, "call-image", tool, json!({ "prompt": "A tree" })),
            vec![returned(SESSION, "call-image", "Job launched", job)],
            succeeded(),
            vec![
                image_notice("ses_other", "image_test", outcome, path, &text),
                image_notice(SESSION, "image_test", outcome, path, &text),
            ],
            if outcome == "completed" {
                image_read(WORK)
            } else {
                Vec::new()
            },
        ]);
        let (run, thread) = Run::resumed(entries, Options::external()).await;
        run.start(turn_input(&thread)).await.unwrap();
        let events = run
            .until(|events| {
                lists(events, "image_test")
                    && root_thread(events).unwrap()["pendingBackgroundWork"] == false
            })
            .await;
        let items = items(&events, "call-image");
        assert_eq!(
            statuses_of(&items),
            ["running", "running", "running", status]
        );
        assert!(items[3].to_string().contains("Image outcome retained"));
        if outcome == "completed" {
            assert_eq!(images(&items[3]), png());
        }
        assert!(roster_empty(&events));
        run.finish().await;
    }
}

fn image_launch(id: &str, job_id: &str) -> Value {
    json!({ "content": [{
        "type": "tool",
        "id": id,
        "name": "experimental_image_generate",
        "executed": false,
        "state": {
            "status": "completed",
            "input": { "prompt": "A tree" },
            "content": [{ "type": "text", "text": "Job launched" }],
            "metadata": { "jobID": job_id, "path": "/tmp/image", "model": "test/image" },
        },
        "time": { "created": 2, "ran": 2, "completed": 2 },
    }] })
}

// TS: "recovers native image job outcomes from %s after reconnect"
#[tokio::test]
async fn recovers_image_outcomes_after_a_reconnect() {
    for source in ["history", "list", "late-preview"] {
        let history = source == "history";
        let mut frames = gap(false, true, image_launch("call-image-gap", "image_gap"));
        if !history {
            let read = [
                asked("rpc.call"),
                reply("rpc.call", json!({ "output": null })),
                out("job.list", json!({ "kind": "shell" })),
                reply("job.list", json!({ "data": [] })),
            ];
            frames.splice(2..2, read);
        }
        let mut notices = json!([]);
        if history {
            notices = json!([{
                "id": "msg_image_gap",
                "time": { "created": 3 },
                "type": "synthetic",
                "text": "Recovered image failure",
                "description": "Image generation",
                "metadata": {
                    "source": "experimental_image_generate",
                    "jobID": "image_gap",
                    "state": "error",
                    "path": "/tmp/image",
                },
            }]);
        }
        let synthetic = json!({ "sessionID": SESSION, "type": "synthetic", "limit": "100" });
        let late = source == "late-preview";
        let mut rest = messages(synthetic, notices);
        if !history {
            rest.extend([
                out("job.list", json!({ "sessionID": SESSION, "kind": "image" })),
                reply_data(
                    "job.list",
                    json!([{
                        "kind": "image",
                        "id": "image_gap",
                        "sessionID": SESSION,
                        "status": if late { "completed" } else { "error" },
                        "path": "/tmp/image",
                        "model": "test/image",
                        "time": { "started": 2, "completed": 3 },
                    }]),
                ),
            ]);
        }
        if late {
            let text = "Image request finished. Saved image: /tmp/image.png (test/image).";
            rest.push(image_notice(
                SESSION,
                "image_gap",
                "completed",
                "/tmp/image",
                text,
            ));
            rest.extend(image_read("/tmp"));
        }
        let mut options = Options::external();
        if !history {
            options.version = "2.2.6";
        }
        let entries = all([prompt_recorded(), frames, rest]);
        let (run, thread) = Run::resumed(entries, options).await;
        run.start(turn_input(&thread)).await.unwrap();
        let events = run
            .until(|events| {
                items(events, "call-image-gap").iter().any(|item| {
                    if late {
                        !images(item).is_empty()
                    } else {
                        item["status"] == "failed"
                    }
                })
            })
            .await;
        let shown = items(&events, "call-image-gap").pop().unwrap().to_string();
        let expected = match source {
            "history" => "Recovered image failure",
            "list" => "Image generation error",
            _ => "Saved image: /tmp/image.png",
        };
        assert!(shown.contains(expected), "{source}: {shown}");
        assert!(lists(&events, "image_gap"));
        run.finish().await;
    }
}

/// Sets its flag when dropped.
struct Interrupted(Arc<AtomicBool>);

impl Drop for Interrupted {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

// TS: "settles a recovered image outcome when preview I/O is interrupted"
#[tokio::test]
async fn settles_a_recovered_image_when_its_preview_is_interrupted() {
    let id = "call-image-slow";
    let notice = json!({
        "id": "msg_image_slow",
        "type": "synthetic",
        "time": { "created": 3 },
        "text": "Image request finished. Saved image: /tmp/image.png (test/image).",
        "description": "Image generation",
        "metadata": {
            "source": "experimental_image_generate",
            "jobID": "image_slow",
            "state": "completed",
            "path": "/tmp/image",
        },
    });
    let synthetic = json!({ "sessionID": SESSION, "type": "synthetic", "limit": "100" });
    let model = json!({
        "providerID": "opencode",
        "id": "big-pickle",
        "variant": "recovery-observed",
    });
    let selected = json!({ "sessionID": SESSION, "model": model });
    let entries = all([
        prompt_recorded(),
        gap(false, true, image_launch(id, "image_slow")),
        messages(synthetic, json!([notice])),
        vec![event("session.model.selected", selected)],
    ]);
    let interrupted = Arc::new(AtomicBool::new(false));
    let mut options = Options::default();
    options.timeouts.inventory = Duration::from_millis(300);
    let flag = Arc::clone(&interrupted);
    options.stat = Arc::new(move |path| {
        assert_eq!(path, Path::new("/tmp/image.png"));
        let reading = Interrupted(Arc::clone(&flag));
        Box::pin(async move {
            let _reading = reading;
            std::future::pending().await
        })
    });
    let (run, thread) = Run::resumed(entries, options).await;
    run.start(turn_input(&thread)).await.unwrap();
    let events = run
        .until(|events| {
            let threads = rows(events, "provider_thread.updated");
            threads.iter().any(|event| {
                let selection = &event["providerThread"]["nativeMetadata"]["modelSelection"];
                selection["options"][0]["value"] == "recovery-observed"
            })
        })
        .await;
    assert!(interrupted.load(Ordering::SeqCst));
    assert!(statuses_of(&items(&events, id)).contains(&"completed"));
    assert!(!run.has_background(&thread).await);
    run.finish().await;
}

// TS: "projects successful native todo updates into one checklist", its ignored calls, and
// "recovers native todo updates missed during reconnect"
#[tokio::test]
async fn shows_todo_updates_only_when_they_succeeded() {
    let todos = json!([{ "content": "Saved", "status": "in_progress" }]);
    let input = json!({ "todos": todos });
    let error = json!({ "type": "unknown", "message": "Unable to update todos" });
    let denied = json!({ "error": error, "executed": false });
    let denied = tool_of(SESSION, "call-denied", denied);
    let unknown = json!({ "todos": [{ "content": "Unknown", "status": "new-status" }] });
    let events = play(all([
        prompted(),
        launched(SESSION, "call-denied", "todowrite", input.clone()),
        vec![event_v2("session.tool.failed", denied)],
        launched(SESSION, "call-malformed", "todowrite", input.clone()),
        vec![returned(SESSION, "call-malformed", "Unrecognized", unknown)],
        launched(SESSION, "call-todo", "todowrite", input.clone()),
        vec![returned(
            SESSION,
            "call-todo",
            "Todos updated",
            input.clone(),
        )],
        succeeded(),
    ]))
    .await;
    assert_eq!(rows(&events, "plan.updated").len(), 1);
    assert_eq!(
        items(&events, "call-denied").pop().unwrap()["status"],
        "failed"
    );
    let malformed = items(&events, "call-malformed").pop().unwrap();
    assert_eq!(malformed["type"], "dynamic_tool");
    assert_eq!(malformed["status"], "completed");
    assert_eq!(of_type(&events, "todo_list").len(), 1);

    let missed = json!({ "content": [{
        "type": "tool",
        "id": "call-todo-gap",
        "name": "todowrite",
        "executed": false,
        "state": {
            "status": "completed",
            "input": input,
            "content": [{ "type": "text", "text": "Todos updated" }],
            "metadata": input,
        },
        "time": { "created": 2, "ran": 2, "completed": 2 },
    }] });
    let events = play(all([prompt_recorded(), gap(false, true, missed)])).await;
    let plans = rows(&events, "plan.updated");
    assert_eq!(plans.len(), 1);
    let step = &plans[0]["plan"]["steps"][0];
    assert_eq!(
        (&step["text"], &step["status"]),
        (&json!("Saved"), &json!("running"))
    );
    assert_eq!(statuses_of(&of_type(&events, "todo_list")), ["completed"]);
}

fn script(session_id: &str, id: &str, text: &str, metadata: &Value) -> Vec<Entry> {
    let mut entries = launched(session_id, id, "execute", json!({ "code": "<script>" }));
    entries.push(returned(session_id, id, text, metadata.clone()));
    entries
}

fn nested_calls(tool: &str, input: &Value) -> Value {
    let tool = format!("{MCP_SERVER}.{tool}");
    let call = json!({ "tool": tool, "status": "completed", "input": input });
    json!({ "toolCalls": [call], "truncated": false })
}

// TS: "keeps a script replayed after a reconnect from taking a later script's page"
#[tokio::test]
async fn a_replayed_script_does_not_take_a_later_scripts_page() {
    let input = json!({ "html": "<p>orbits</p>", "title": "Orbits", "height": 480 });
    let metadata = nested_calls("html_render", &input);
    let replayed = json!({ "content": [{
        "type": "tool",
        "id": "call-first",
        "name": "execute",
        "executed": true,
        "state": {
            "status": "completed",
            "input": { "code": "<script>" },
            "content": [{ "type": "text", "text": "\"done\"" }],
            "metadata": metadata,
        },
        "time": { "created": 2, "ran": 2, "completed": 2 },
    }] });
    let in_message = |entries: Vec<Entry>| -> Vec<Entry> {
        let entries = entries.into_iter().map(|entry| match entry {
            Entry::Event { mut event, label } => {
                event["data"]["assistantMessageID"] = json!("msg_assistant_gap");
                Entry::Event { event, label }
            }
            entry => entry,
        });
        entries.collect()
    };
    let entries = all([
        prompt_recorded(),
        in_message(script(SESSION, "call-first", "\"done\"", &metadata)),
        gap(true, false, replayed),
        no_requests(SESSION),
        in_message(script(SESSION, "call-second", "\"done\"", &metadata)),
        succeeded(),
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    let ids = [0, 1].map(|index| {
        format!("thread_opencode2-adapter-0000000{index}-0000-4000-8000-000000000000-html")
    });
    for id in &ids {
        let reference = HtmlRenderReference {
            attachment_id: id.clone(),
            title: "Orbits".to_owned(),
            height: 480.0,
            heights: None,
        };
        run.mcp_sessions.record_html_render(
            THREAD,
            "<p>orbits</p>",
            None,
            "Orbits",
            480.0,
            reference,
        );
    }
    run.start(turn_input(&thread)).await.unwrap();
    let events = run.ended(1).await;
    let mut shown: Vec<(Value, String)> = Vec::new();
    for item in of_type(&events, "dynamic_tool") {
        let page = html_render_from_tool_item(item["toolName"].as_str(), item.get("output"));
        let Some(page) = page else { continue };
        match shown.iter_mut().find(|(id, _)| *id == item["id"]) {
            Some((_, attachment)) => *attachment = page.attachment_id,
            None => shown.push((item["id"].clone(), page.attachment_id)),
        }
    }
    let shown: Vec<String> = shown
        .into_iter()
        .map(|(_, attachment)| attachment)
        .collect();
    assert_eq!(shown, ids);
    run.finish().await;
}

/// `nestedLaunch`: a foreground child that starts a background child of its own.
fn nested_launch() -> Vec<Entry> {
    let created = |child: &str, parent: &str, title: &str| {
        let fields = json!({ "parentID": parent, "title": title });
        event("session.created", with(child_created(child), fields))
    };
    let middle = json!({ "description": "Middle", "prompt": "delegate" });
    let deep = json!({ "description": "Deep", "prompt": "sleep", "background": true });
    let returned_v1 = |session_id: &str, id: &str, text: &str, child: &str, status: &str| {
        let metadata = json!({ "sessionID": child, "status": status, "truncated": false });
        let content = json!([{ "type": "text", "text": text }]);
        let result = json!({ "content": content, "metadata": metadata, "executed": false });
        event("session.tool.success", tool_of(session_id, id, result))
    };
    let working = "The subagent is working in the background.";
    let done = format!("<subagent sessionID=\"{MIDDLE}\" state=\"completed\">");
    all([
        prompted(),
        vec![execution(SESSION, "started")],
        launched(SESSION, "call-middle", "subagent", middle),
        vec![
            created(MIDDLE, SESSION, "Middle"),
            progress(SESSION, "call-middle", MIDDLE),
            execution(MIDDLE, "started"),
        ],
        launched(MIDDLE, "call-deep", "subagent", deep),
        vec![
            created(DEEP, MIDDLE, "Deep"),
            progress(MIDDLE, "call-deep", DEEP),
            returned_v1(MIDDLE, "call-deep", working, DEEP, "running"),
            execution(DEEP, "started"),
            execution(MIDDLE, "succeeded"),
            returned_v1(SESSION, "call-middle", &done, MIDDLE, "completed"),
            execution(SESSION, "succeeded"),
        ],
    ])
}

fn deep_report(state: &str) -> Entry {
    let metadata = json!({
        "source": "subagent",
        "childID": DEEP,
        "agent": "General",
        "state": state,
    });
    let text = format!(
        "<subagent sessionID=\"{DEEP}\" state=\"{state}\" description=\"Deep\">\nDEEP_OK\n</subagent>"
    );
    let payload = json!({ "text": text, "description": "Deep", "metadata": metadata });
    let data = json!({
        "inboxID": "msg_deep_report",
        "sessionID": MIDDLE,
        "item": { "type": "synthetic", "payload": payload, "delivery": "steer" },
    });
    event("session.inbox.enqueued", data)
}

// TS: "shows send_to_user messages a subagent's Code Mode script sends"
#[tokio::test]
async fn shows_the_messages_a_subagents_script_sends_once() {
    let message = "Subagent mid-turn note";
    let input = json!({ "message": message });
    let sent = json!({ "sentMessage": message });
    let text = json!({ "content": sent.to_string() }).to_string();
    let metadata = json!({ "sessionID": MIDDLE, "status": "completed", "truncated": false });
    let entries = all([
        nested_launch().drain(..7).collect(),
        vec![execution(MIDDLE, "started")],
        script(
            MIDDLE,
            "call-child",
            &text,
            &nested_calls("send_to_user", &input),
        ),
        vec![
            execution(MIDDLE, "succeeded"),
            returned(SESSION, "call-middle", "Done", metadata),
        ],
        succeeded(),
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.mcp_sessions
        .record_tool_result(THREAD, "send_to_user", &input, &sent, None, None);
    run.start(turn_input(&thread)).await.unwrap();
    let events = run.ended(1).await;
    let subagents = rows(&events, "subagent.updated");
    let child_thread = subagents
        .iter()
        .map(|event| event["subagent"]["childThreadId"].clone())
        .find(|id| !id.is_null());
    let shown: Vec<(Value, String)> = of_type(&events, "dynamic_tool")
        .into_iter()
        .filter_map(|item| {
            let sent = sent_message_from_tool_item(item["toolName"].as_str(), item.get("output"));
            Some((item["threadId"].clone(), sent?))
        })
        .collect();
    assert_eq!(shown, [(child_thread.unwrap(), message.to_owned())]);
    run.finish().await;
}

// TS: "keeps the answer and shows a shell report delivered into the turn after it"
#[tokio::test]
async fn keeps_the_answer_before_a_delivered_shell_report() {
    let answer = "The screenshot is at shots/home.png";
    let payload = json!({
        "text": "<shell id=\"sh_dev\" state=\"completed\">dev server stopped</shell>",
        "description": "Dev server",
        "metadata": { "source": "shell", "shellID": "sh_dev", "state": "completed" },
    });
    let turn = vec![
        execution(SESSION, "started"),
        text_ended(SESSION, "msg_answer", answer),
        enqueued("msg_shell_report", "synthetic", payload),
        delivered(SESSION, "msg_shell_report"),
        text_ended(
            SESSION,
            "msg_note_reply",
            "The dev server I started has stopped.",
        ),
        execution(SESSION, "succeeded"),
    ];
    let events = play(all([prompted(), turn])).await;
    assert!(!of_type(&events, "notification").is_empty());
    let mut messages = of_type(&events, "assistant_message");
    messages.retain(|item| item["text"] == answer);
    assert_eq!(messages.last().unwrap()["phase"], "final_answer");
}

// TS: "tracks native background shells through launch, retained output, stop=%s"
#[tokio::test]
async fn tracks_a_background_shell_until_it_ends_or_is_stopped() {
    let id = "sh_background";
    for stop in ["exit", "failed", "burst", "task", "thread", "poll"] {
        let stopped = ["task", "thread", "poll"].contains(&stop);
        let input = json!({ "command": "echo retained", "background": true });
        let mut ending = Vec::new();
        if !stopped {
            let code = if stop == "failed" { 7 } else { 0 };
            ending.push(gated(exited(id, code), "shell-exit"));
        }
        if stop == "burst" {
            for part in 0..5_u64 {
                let mut text = "x".repeat(65_536);
                if part == 4 {
                    text = "x".repeat(65_519) + "FINAL DIAGNOSTIC\n";
                }
                let cursor = json!({ "cursor": (9 + part * 65_536).to_string() });
                let size = 9 + 5 * 65_536;
                let mut answer = page(&text, 9 + (part + 1) * 65_536);
                answer["data"]["size"] = json!(size);
                ending.extend([out("shell.output", cursor), reply("shell.output", answer)]);
            }
        } else {
            ending.extend(output(page("", 9)));
        }
        if stopped {
            ending.extend([
                out(
                    "shell.remove",
                    json!({ "id": id, "location[directory]": WORK }),
                ),
                exited(id, 143),
                reply("shell.remove", Value::Null),
            ]);
        }
        let entries = all([
            prompted(),
            vec![execution(SESSION, "started")],
            launched(SESSION, "call-shell", "shell", input),
            vec![returned(
                SESSION,
                "call-shell",
                "Launched",
                json!({ "shellID": id }),
            )],
            output(page("retained\n", 9)),
            if stop == "poll" {
                output(json!("<hang>"))
            } else {
                Vec::new()
            },
            succeeded(),
            ending,
        ]);
        let (run, thread) = Run::resumed(entries, Options::default()).await;
        run.start(turn_input(&thread)).await.unwrap();
        run.ended(1).await;
        run.until(|events| {
            let shells = of_type(events, "command_execution");
            shells.iter().any(|item| item["output"] == "retained\n")
        })
        .await;
        assert!(run.has_background(&thread).await);
        for awaited in [true, false, true] {
            let ids = [id, id, "sh_unknown"];
            assert_eq!(await_tasks(&run, &thread, &ids, awaited).await, [id]);
            run.until(|events| {
                let thread = root_thread(events).unwrap();
                let task = &thread["providerThread"]["pendingBackgroundTasks"][0];
                task["taskId"] == id && (task["awaited"] == true) == awaited
            })
            .await;
        }
        let foreign = other_thread("ses_foreign");
        assert!(await_tasks(&run, &foreign, &[id], false).await.is_empty());
        match stop {
            "thread" => run.stop(&thread, &turn_id(), true).await.unwrap(),
            "task" | "poll" => stop_shell(&run, &thread, id).await,
            _ => run.release("shell-exit"),
        }
        let events = run.until(roster_empty).await;
        assert!(!run.has_background(&thread).await);
        assert!(await_tasks(&run, &thread, &[id], true).await.is_empty());
        let shell = of_type(&events, "command_execution").pop().unwrap();
        let status = match stop {
            "failed" => "failed",
            _ if stopped => "interrupted",
            _ => "completed",
        };
        assert_eq!(shell["status"], status, "{stop}");
        if stop == "failed" {
            assert_eq!(shell["exitCode"], 7);
        }
        let expected = if stop == "burst" {
            "x".repeat(262_127) + "FINAL DIAGNOSTIC\n"
        } else {
            "retained\n".to_owned()
        };
        assert!(shell["output"] == *expected, "{stop}: another output");
        assert!(of_type(&events, "subagent").is_empty());
        run.finish().await;
    }
}

fn shell_info(id: &str, session_id: &str, exit: Option<i64>) -> Value {
    let info = json!({
        "id": id,
        "command": "sleep 600",
        "status": if exit.is_some() { "exited" } else { "running" },
        "cwd": WORK,
        "shell": "/bin/sh",
        "file": "/remote/output",
        "metadata": { "sessionID": session_id },
        "time": { "started": 1 },
    });
    match exit {
        Some(exit) => with(info, json!({ "exit": exit })),
        None => info,
    }
}

// TS: "recovers only owned native shells using %s inventory"
#[tokio::test]
async fn recovers_only_its_own_shells() {
    let id = "sh_recovered";
    for discovery in [
        "shell",
        "job",
        "fallback",
        "descendant",
        "settled",
        "exited",
        "anchored",
        "awaited",
    ] {
        let settled = discovery == "settled";
        let info = shell_info(id, SESSION, settled.then_some(0));
        let mut inventory = Vec::new();
        if discovery != "shell" {
            let query = json!({ "sessionID": SESSION, "kind": "shell", "descendants": "true" });
            let owner = if discovery == "descendant" {
                "ses_descendant"
            } else {
                SESSION
            };
            let job = json!({
                "kind": "shell",
                "shellID": id,
                "sessionID": owner,
                "command": "sleep 600",
                "status": if settled { "completed" } else { "running" },
            });
            let answer = if discovery == "fallback" {
                failure("job.list", 404, json!({}))
            } else {
                reply_data("job.list", json!([job]))
            };
            inventory.extend([out("job.list", query), answer]);
        }
        if ["shell", "fallback"].contains(&discovery) {
            let other = shell_info("sh_other", "ses_other", None);
            let listed = located(json!([info, other]));
            inventory.extend([asked("shell.list"), reply("shell.list", listed)]);
        }
        inventory.extend([
            out("shell.get", json!({ "id": id })),
            reply("shell.get", located(info)),
            out("shell.output", json!({ "id": id, "cursor": "0" })),
            reply("shell.output", page("retained", 8)),
        ]);
        let mut entries = Vec::new();
        if discovery == "exited" {
            entries.push(gated(exited(id, 0), "recovered-exit"));
        }
        if !settled {
            let answer = if discovery == "exited" {
                page(" finished", 17)
            } else {
                page("", 8)
            };
            entries.extend([
                out("shell.output", json!({ "id": id, "cursor": "8" })),
                reply("shell.output", answer),
            ]);
            if discovery != "exited" {
                entries.extend(removed(id));
            }
        }
        let version = if discovery == "shell" {
            "2.2.1"
        } else {
            "2.2.6"
        };
        let options = Options {
            version,
            ..Options::external()
        };
        let mut thread = provider_thread();
        let awaited = discovery == "awaited";
        let mut task = json!({ "taskId": id, "kind": "command", "description": "sleep 600" });
        if awaited {
            task["awaited"] = json!(true);
            thread["pendingBackgroundTasks"] = json!([task]);
        }
        if discovery == "anchored" {
            thread["lastRunOrdinal"] = json!(7);
        }
        let run = Run::open(resumed_with(version, inventory, entries), options).await;
        let thread = run.resume(thread, policy(false)).await;
        let tasks = thread["pendingBackgroundTasks"].as_array().cloned();
        let expected = if settled { Vec::new() } else { vec![task] };
        assert_eq!(tasks.unwrap_or_default(), expected, "{discovery}");
        assert_eq!(run.has_background(&thread).await, !settled);
        stop_shell(&run, &thread, "sh_other").await;
        let matched = await_tasks(&run, &thread, &[id, "sh_other"], true).await;
        assert_eq!(matched, if settled { vec![] } else { vec![id] });
        if discovery == "exited" {
            run.release("recovered-exit");
        } else {
            stop_shell(&run, &thread, id).await;
        }
        let events = run
            .until(|events| {
                let shells = of_type(events, "command_execution");
                let ended = shells
                    .last()
                    .is_some_and(|item| item["status"] != "running");
                ended && roster_empty(events)
            })
            .await;
        assert!(!run.has_background(&thread).await);
        assert_eq!(root_thread(&events).unwrap()["sessionScoped"], true);
        let shells = of_type(&events, "command_execution");
        let run_id = if discovery == "anchored" {
            json!(derive::run(THREAD, 7))
        } else {
            Value::Null
        };
        assert!(shells.iter().all(|item| item["runId"] == run_id));
        assert!(shells.iter().all(|item| item["id"] == shells[0]["id"]));
        assert_eq!(shells[0]["input"], "sleep 600");
        assert_eq!(shells[0]["output"], "retained");
        let last = shells.last().unwrap();
        let (status, output) = match discovery {
            "exited" => ("completed", "retained finished"),
            "settled" => ("completed", "retained"),
            _ => ("interrupted", "retained"),
        };
        assert_eq!(last["status"], status, "{discovery}");
        assert_eq!(last["output"], output, "{discovery}");
        run.finish().await;
    }
}

// Own test: TypeScript names no case for the text of a stop OpenCode refuses.
#[tokio::test]
async fn reports_a_shell_it_could_not_stop() {
    let id = "sh_refused";
    let running = shell_info(id, SESSION, None);
    let entries = all([
        opening(),
        loaded(SESSION),
        vec![
            asked("shell.list"),
            reply("shell.list", located(json!([running]))),
            out("shell.get", json!({ "id": id })),
            reply("shell.get", located(running)),
        ],
        output(page("", 0)),
        output(page("", 0)),
        vec![
            out("shell.remove", json!({ "id": id })),
            failure("shell.remove", 500, json!({})),
        ],
    ]);
    let run = Run::open(entries, Options::version("2.2.1")).await;
    let thread = run.resume(provider_thread(), policy(false)).await;
    let stop = json!({ "providerThread": thread, "taskId": id });
    let refused = run.runtime.stop_task(input(stop)).unwrap();
    let refused = run.answer(refused).await.unwrap_err();
    assert_eq!(refused.tag(), "ProviderAdapterProtocolError");
    let detail = "Could not stop the OpenCode shell.";
    assert!(refused.to_string().contains(detail), "{refused}");
    assert!(run.has_background(&thread).await);
    run.finish().await;
}

// TS: "continues recovering and stopping native work when shell %s fails"
#[tokio::test]
async fn keeps_recovering_and_stopping_when_one_shell_fails() {
    let ids = ["sh_unreachable", "sh_stoppable"];
    let read = |id: &str| {
        vec![
            out("shell.output", json!({ "id": id })),
            reply("shell.output", page("", 0)),
        ]
    };
    let get = |id: &str| {
        vec![
            out("shell.get", json!({ "id": id })),
            reply("shell.get", located(shell_info(id, SESSION, None))),
        ]
    };
    for failing in ["remove", "lookup", "output", "timeout"] {
        let infos = ids.map(|id| shell_info(id, SESSION, None));
        let mut inventory = vec![
            asked("shell.list"),
            reply("shell.list", located(json!(infos))),
        ];
        let mut first = get(ids[0]);
        if failing == "lookup" {
            first[1] = failure("shell.get", 500, json!({}));
        } else {
            let mut output = read(ids[0]);
            if failing == "output" {
                output[1] = failure("shell.output", 500, json!({}));
            }
            first.extend(output);
        }
        let timed_out = failing == "timeout";
        if timed_out {
            let unrelated = || execution("ses_unrelated", "succeeded");
            inventory.extend([
                out("shell.get", json!({ "id": ids[0] })),
                reply("shell.get", json!("<hang>")),
                gated(unrelated(), "recovery-pending"),
                // The poll reads both shells at once, in either order.
                asked("shell.output"),
                asked("shell.output"),
                reply("shell.output", page("", 0)),
                reply("shell.output", page("", 0)),
                gated(unrelated(), "polled"),
            ]);
        } else {
            inventory.extend(all([first, get(ids[1]), read(ids[1])]));
        }
        let refused = failing == "remove";
        let mut first_removal = removed(ids[0]);
        if refused {
            first_removal[1] = failure("shell.remove", 500, json!({}));
        }
        let entries = all([
            background_launch(CHILD),
            read(ids[0]),
            first_removal,
            read(ids[1]),
            removed(ids[1]),
            interrupted(CHILD),
            interrupted(SESSION),
            vec![execution(SESSION, "interrupted")],
            if refused {
                all([read(ids[0]), removed(ids[0])])
            } else {
                Vec::new()
            },
        ]);
        let entries = resumed_with("2.2.1", inventory, entries);
        let mut options = Options::version("2.2.1");
        if timed_out {
            options.timeouts.inventory = Duration::from_millis(300);
            // The whole recovery began before the first shell's own limit, so it ends first.
            options.hold = Arc::new(|path| {
                (path == "/api/shell")
                    .then(|| Box::pin(tokio::time::sleep(Duration::from_millis(50))) as _)
            });
        }
        let run = Run::open(entries, options).await;
        let thread = run.resume(provider_thread(), policy(false)).await;
        assert_eq!(
            thread["pendingBackgroundTasks"].as_array().unwrap().len(),
            2
        );
        run.until(|events| ids.iter().all(|id| !items(events, id).is_empty()))
            .await;
        if timed_out {
            run.release("recovery-pending");
            run.reached("polled").await;
            for id in ids {
                assert_eq!(run.answered(&format!("/api/shell/{id}/output")), 1);
            }
            run.release("polled");
        }
        run.start(turn_input(&thread)).await.unwrap();
        run.until(|events| {
            let subagents = rows(events, "subagent.updated");
            subagents
                .iter()
                .any(|event| !event["subagent"]["childThreadId"].is_null())
        })
        .await;
        run.stop(&thread, &turn_id(), true).await.unwrap();
        assert_eq!(run.statuses(1).await, ["interrupted"]);
        assert_eq!(run.has_background(&thread).await, refused, "{failing}");
        if refused {
            stop_shell(&run, &thread, ids[0]).await;
        }
        assert!(!run.has_background(&thread).await);
        run.finish().await;
    }
}

fn returned_running(id: &str) -> Entry {
    let text = "The subagent is working in the background.";
    let metadata = json!({ "sessionID": CHILD, "status": "running" });
    returned(SESSION, id, text, metadata)
}

fn launched_and_running() -> Vec<Entry> {
    let mut entries = background_launch(CHILD);
    entries.push(returned_running("call-background"));
    entries.push(execution(CHILD, "started"));
    entries
}

/// `callAgain`: another call to the child that already runs or ran.
fn call_again(id: &str, writes_rules: bool, background: bool) -> Vec<Entry> {
    let mut input = json!({
        "description": "Again",
        "prompt": "also this",
        "sessionID": CHILD,
    });
    if background {
        input["background"] = json!(true);
    }
    let mut entries = launched(SESSION, id, "subagent", input);
    entries.push(progress(SESSION, id, CHILD));
    if writes_rules {
        entries.extend(updated(CHILD, json!("<any>")));
    }
    if background {
        entries.push(returned_running(id));
    }
    entries
}

fn child_report(inbox_id: &str, text: &str) -> Entry {
    report(inbox_id, CHILD, "completed", text)
}

fn quota() -> Value {
    json!({ "type": "provider.quota", "message": "Rate limit exceeded." })
}

/// What resuming the child's own thread reads and writes, with a shell that has ended.
fn child_recovered() -> Vec<Entry> {
    let ended = json!({ "command": "echo done", "time": { "started": 1, "completed": 2 } });
    let shell = with(shell_info("sh_old_child", CHILD, Some(0)), ended);
    let id = json!({ "id": "sh_old_child" });
    all([
        loaded(CHILD),
        vec![
            asked("shell.list"),
            reply("shell.list", located(json!([shell]))),
            out("shell.get", id.clone()),
            reply("shell.get", located(shell)),
            out("shell.output", id),
            reply("shell.output", page("done", 4)),
        ],
        updated(CHILD, json!("<any>")),
    ])
}

async fn resume_child(run: &Run) {
    let instance = Some("opencode");
    let child_thread = IdAllocatorV2::default().subagent_thread(OPENCODE_PROVIDER, instance, CHILD);
    let mut thread = provider_thread();
    thread["id"] = json!(derive::provider_thread(OPENCODE_PROVIDER, instance, CHILD));
    thread["appThreadId"] = json!(child_thread);
    thread["nativeThreadRef"]["nativeId"] = json!(CHILD);
    let resumed = run.runtime.resume_thread(input(json!({
        "providerThread": thread,
        "threadId": child_thread,
        "modelSelection": big_pickle(),
        "runtimePolicy": policy(false),
    })));
    run.answer(resumed).await.unwrap();
}

// TS: "settles a failed background subagent with recovered child=%s" and "settles the background call a foreground call joined to a failed child"
#[tokio::test]
async fn a_failed_background_child_settles_its_calls() {
    let alone = vec![execution(SESSION, "succeeded"), failed_with(CHILD, quota())];
    let joined = all([
        call_again("call-again", true, false),
        vec![failed_with(CHILD, quota())],
        succeeded(),
    ]);
    for (rest, count, recovered) in [
        (alone.clone(), 1, false),
        (alone, 1, true),
        (joined, 2, false),
    ] {
        let mut entries = all([launched_and_running(), rest]);
        let mut options = Options::default();
        if recovered {
            entries.splice(0..0, child_recovered());
            options.version = "2.2.1";
        }
        let (run, thread) = Run::resumed(entries, options).await;
        if recovered {
            resume_child(&run).await;
        }
        run.start(turn_input(&thread)).await.unwrap();
        let events = run
            .until(|events| {
                let calls = calls(events);
                let failed = calls.values().filter(|(status, _)| status == "failed");
                failed.count() == count && roster_empty(events)
            })
            .await;
        let children = rows(&events, "provider_thread.updated").into_iter();
        let children: Vec<Value> = children
            .filter(|event| {
                let thread = &event["providerThread"];
                thread["nativeThreadRef"]["nativeId"] == CHILD && !thread["ownerNodeId"].is_null()
            })
            .collect();
        for status in ["active", "idle"] {
            assert!(
                children
                    .iter()
                    .any(|event| event["providerThread"]["status"] == status)
            );
        }
        assert!(children.iter().all(|event| event["sessionScoped"] != true));
        run.ended(1).await;
        assert!(!run.has_background(&thread).await);
        run.finish().await;
    }
}

// TS: "settles every call that joined a running subagent with its one report", "keeps a call to a
// finished subagent for its own run's report" and "settles a resumed subagent's calls when $name"
#[tokio::test]
async fn each_call_gets_the_report_of_its_own_run() {
    let said = |text: &str, run: u64| text_ended(CHILD, &format!("msg_child_{run}"), text);
    let started = || execution(CHILD, "started");
    let ended = || execution(CHILD, "succeeded");
    let again = || call_again("call-again", true, true);
    let later = || call_again("call-later", false, true);
    let first_done = returned(
        SESSION,
        "call-background",
        "FIRST_OK",
        json!({ "sessionID": CHILD, "status": "completed" }),
    );
    let mut launched_only = background_launch(CHILD);
    launched_only.push(started());
    let cases = [
        (
            "one report for a joined run",
            all([
                launched_and_running(),
                again(),
                vec![execution(SESSION, "succeeded"), ended()],
                vec![child_report("msg_report", "CHILD_OK")],
            ]),
            vec![("call-background", "CHILD_OK"), ("call-again", "CHILD_OK")],
        ),
        (
            "a finished run's report before the next run",
            all([
                launched_and_running(),
                vec![ended()],
                again(),
                vec![child_report("msg_report_1", "FIRST_OK"), started(), ended()],
                succeeded(),
                vec![child_report("msg_report_2", "SECOND_OK")],
            ]),
            vec![("call-background", "FIRST_OK"), ("call-again", "SECOND_OK")],
        ),
        (
            "an earlier run's report never arrived",
            all([
                launched_and_running(),
                again(),
                vec![said("FIRST_OK", 1), ended()],
                later(),
                vec![started(), said("SECOND_OK", 2), ended()],
                succeeded(),
                vec![child_report("msg_report_2", "SECOND_OK")],
            ]),
            vec![
                ("call-background", "FIRST_OK"),
                ("call-again", "FIRST_OK"),
                ("call-later", "SECOND_OK"),
            ],
        ),
        (
            "both runs' reports arrive after the runs ended",
            all([
                launched_and_running(),
                vec![ended()],
                again(),
                vec![started(), ended()],
                vec![
                    child_report("msg_report_1", "FIRST_OK"),
                    child_report("msg_report_2", "SECOND_OK"),
                ],
                succeeded(),
            ]),
            vec![("call-background", "FIRST_OK"), ("call-again", "SECOND_OK")],
        ),
        (
            "two runs with the same answer report late",
            all([
                launched_and_running(),
                vec![said("DONE", 1), ended()],
                again(),
                vec![started(), said("DONE", 2), ended()],
                vec![child_report("msg_report_1", "DONE")],
                later(),
                vec![started(), child_report("msg_report_2", "DONE")],
                vec![said("THIRD_OK", 3), ended()],
                succeeded(),
                vec![child_report("msg_report_3", "THIRD_OK")],
            ]),
            vec![
                ("call-background", "DONE"),
                ("call-again", "DONE"),
                ("call-later", "THIRD_OK"),
            ],
        ),
        (
            "the call it joined already returned",
            all([
                launched_only,
                again(),
                vec![ended(), first_done],
                succeeded(),
                vec![child_report("msg_report", "CHILD_OK")],
            ]),
            vec![("call-background", "FIRST_OK"), ("call-again", "CHILD_OK")],
        ),
    ];
    for (name, entries, expected) in cases {
        let (run, thread) = Run::resumed(entries, Options::default()).await;
        run.start(turn_input(&thread)).await.unwrap();
        let events = run
            .until(|events| {
                let calls = calls(events);
                let completed = calls.values().filter(|(status, _)| status == "completed");
                completed.count() == expected.len() && roster_empty(events)
            })
            .await;
        let expected: HashMap<String, (String, Value)> = expected
            .into_iter()
            .map(|(id, result)| (id.to_owned(), ("completed".to_owned(), json!(result))))
            .collect();
        assert_eq!(calls(&events), expected, "{name}");
        run.finish().await;
    }
}

// TS: "keeps a finished background subagent's queued report pending until its native continuation
// ends"
#[tokio::test]
async fn a_queued_report_stays_pending_until_its_continuation_ends() {
    let entries = all([
        nested_launch(),
        vec![
            execution(DEEP, "succeeded"),
            deep_report("completed"),
            model_selected(SESSION, "queued"),
            gated(execution(MIDDLE, "started"), "continue"),
            delivered(MIDDLE, "msg_deep_report"),
            text_ended(MIDDLE, "msg_native_continuation", "GRANDCHILD_OK"),
            execution(MIDDLE, "succeeded"),
            model_selected(SESSION, "drained"),
        ],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.selected("queued").await;
    assert!(run.has_background(&thread).await);
    let pending = |events: &[Value]| -> Option<Value> {
        let threads = rows(events, "provider_thread.updated").into_iter();
        threads
            .filter(|event| event["providerThread"]["nativeThreadRef"]["nativeId"] == MIDDLE)
            .filter_map(|event| event.get("pendingBackgroundWork").cloned())
            .next_back()
    };
    let queued = run.until(|_| true).await;
    assert_eq!(pending(&queued), Some(json!(true)));
    run.release("continue");
    run.selected("drained").await;
    let events = run.until(|_| true).await;
    let after = &events[queued.len()..];
    let statuses: Vec<(String, String)> = child_turns(after, MIDDLE);
    let turn = |status: &str| ("2".to_owned(), status.to_owned());
    assert_eq!(statuses, [turn("running"), turn("completed")]);
    let at = |found: &dyn Fn(&Value) -> bool| after.iter().position(found).unwrap();
    let answered = at(&|event| event["message"]["text"] == "GRANDCHILD_OK");
    let completed = at(&|event| {
        event["providerTurn"]["nativeTurnRef"]["nativeId"] == format!("{MIDDLE}:turn:2")
            && event["providerTurn"]["status"] == "completed"
    });
    let idle = at(&|event| {
        event["providerThread"]["nativeThreadRef"]["nativeId"] == MIDDLE
            && event["pendingBackgroundWork"] == false
    });
    assert!(answered < completed && completed < idle);
    assert_eq!(pending(&events), Some(json!(false)));
    assert!(!run.has_background(&thread).await);
    run.finish().await;
}

// TS: "clears a nested report cancelled during a held wake"
#[tokio::test]
async fn clears_a_nested_report_cancelled_during_a_held_wake() {
    let mut nested: Vec<Entry> = nested_launch().drain(3..).collect();
    nested.truncate(nested.len() - 2);
    let metadata = json!({ "sessionID": MIDDLE, "status": "completed", "truncated": false });
    let cancelled = json!({ "sessionID": MIDDLE, "inboxID": "msg_deep_report" });
    let entries = all([
        background_launch(CHILD),
        succeeded(),
        vec![
            execution(CHILD, "succeeded"),
            child_report("msg_report", "CHILD_OK"),
            execution(SESSION, "started"),
        ],
        nested,
        vec![
            returned(SESSION, "call-middle", "MIDDLE_OK", metadata),
            execution(DEEP, "succeeded"),
            deep_report("completed"),
            event("session.inbox.cancelled", cancelled),
            execution(SESSION, "succeeded"),
            model_selected(SESSION, "held"),
            gated(model_selected(SESSION, "drained"), "drained"),
        ],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.reached("drained").await;
    run.selected("held").await;
    let offers = run.offers(1).await;
    assert_eq!(run.offered(), 1);
    let wake = continuation_turn(&thread, &offers[0], "wake");
    run.start(wake).await.unwrap();
    run.release("drained");
    run.selected("drained").await;
    assert!(!run.has_background(&thread).await);
    run.finish().await;
}

// TS: "marks a shell OpenCode started on its own before T3 runs the wake, shell %s"
#[tokio::test]
async fn a_held_wakes_shell_can_be_awaited_only_while_it_runs() {
    let id = "sh_wake";
    let shell_report = |state: &str, extra: Value| {
        let metadata = json!({ "source": "shell", "shellID": id, "state": state });
        let payload = json!({
            "text": format!("<shell id=\"{id}\" state=\"{state}\">done</shell>"),
            "description": "vp test",
            "metadata": with(metadata, extra),
        });
        enqueued("msg_shell_report", "synthetic", payload)
    };
    for shell in ["running", "exited", "timeout", "held", "sync"] {
        let mut metadata = json!({ "shellID": id });
        if shell == "sync" {
            metadata["exit"] = json!(0);
        }
        let mut info = shell_info(id, SESSION, None);
        info["command"] = json!("vp test");
        let mut ending = Vec::new();
        if shell == "held" {
            ending.push(shell_report("completed", json!({})));
        }
        ending.push(execution(SESSION, "succeeded"));
        match shell {
            "exited" => ending.extend([exited(id, 7), shell_report("error", json!({}))]),
            "timeout" => ending.extend([
                event("shell.exited", json!({ "id": id, "status": "timeout" })),
                shell_report("completed", json!({ "timeout": true })),
            ]),
            _ => {}
        }
        ending.push(model_selected(SESSION, "launched"));
        let reads = match shell {
            "held" => 2,
            "sync" => 0,
            _ => 1,
        };
        for _ in 0..reads {
            ending.extend(output(page("", 0)));
        }
        let input = json!({ "command": "vp test", "background": true });
        let entries = all([
            background_launch(CHILD),
            succeeded(),
            vec![
                execution(CHILD, "succeeded"),
                child_report("msg_report", "CHILD_OK"),
                execution(SESSION, "started"),
            ],
            launched(SESSION, "call-wake-shell", "shell", input),
            vec![
                returned(SESSION, "call-wake-shell", "Launched", metadata),
                event("shell.created", json!({ "info": info })),
            ],
            ending,
        ]);
        let (run, thread) = Run::resumed(entries, Options::default()).await;
        run.start(turn_input(&thread)).await.unwrap();
        run.selected("launched").await;
        let matched = await_tasks(&run, &thread, &[id], true).await;
        let expected = if shell == "running" { vec![id] } else { vec![] };
        assert_eq!(matched, expected, "{shell}");
        if shell == "sync" {
            run.finish().await;
            continue;
        }
        let offers = run.offers(1).await;
        let wake = continuation_turn(&thread, &offers[0], "wake");
        run.start(wake).await.unwrap();
        let listed = |events: &[Value]| -> Option<Value> {
            let threads = rows(events, "provider_thread.updated").into_iter();
            let mut tasks = threads.flat_map(|event| {
                let tasks = &event["providerThread"]["pendingBackgroundTasks"];
                tasks.as_array().cloned().unwrap_or_default()
            });
            tasks.find(|task| task["taskId"] == id)
        };
        if shell == "running" {
            let events = run.until(|events| listed(events).is_some()).await;
            assert_eq!(listed(&events).unwrap()["awaited"], true);
            run.finish().await;
            continue;
        }
        let events = run
            .until(|events| {
                let shells = of_type(events, "command_execution");
                shells.iter().any(|item| item["status"] != "running")
            })
            .await;
        let mut shells = of_type(&events, "command_execution");
        shells.retain(|item| item["status"] != "running");
        let status = if shell == "held" {
            "completed"
        } else {
            "failed"
        };
        assert_eq!(shells[0]["status"], status, "{shell}");
        if shell == "exited" {
            assert_eq!(shells[0]["exitCode"], 7);
        }
        assert!(listed(&events).is_none_or(|task| task["awaited"] != true));
        run.finish().await;
    }
}

// TS: "clears the caller's pending work when a called session's held wake runs"
#[tokio::test]
async fn clears_the_callers_work_when_a_called_sessions_wake_runs() {
    let result = json!({ "sessionID": OTHER, "status": "completed", "truncated": false });
    let content = json!([{ "type": "text", "text": "OTHER_OK" }]);
    let result = json!({ "content": content, "metadata": result, "executed": false });
    let entries = all([
        loaded(OTHER),
        vec![execution(OTHER, "started"), execution(OTHER, "succeeded")],
        prompted(),
        vec![execution(SESSION, "started")],
        launched(
            SESSION,
            "call-other",
            "subagent",
            json!({ "description": "Other", "prompt": "again" }),
        ),
        vec![
            progress(SESSION, "call-other", OTHER),
            event(
                "session.tool.success",
                tool_of(SESSION, "call-other", result),
            ),
        ],
        succeeded(),
        vec![gated(model_selected(OTHER, "drained"), "drained")],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    let other = run.resume(other_thread(OTHER), policy(false)).await;
    let offers = run.offers(1).await;
    run.start(turn_input(&thread)).await.unwrap();
    run.reached("drained").await;
    let pending = |events: &[Value], session_id: &str| -> Option<Value> {
        let threads = rows(events, "provider_thread.updated").into_iter();
        threads
            .filter(|event| event["providerThread"]["nativeThreadRef"]["nativeId"] == session_id)
            .filter_map(|event| event.get("pendingBackgroundWork").cloned())
            .next_back()
    };
    run.until(|events| pending(events, SESSION) == Some(json!(true)))
        .await;
    let wake = continuation_turn(&other, &offers[0], "wake");
    run.start(wake).await.unwrap();
    run.release("drained");
    run.selected("drained").await;
    let events = run.until(|_| true).await;
    assert_eq!(pending(&events, OTHER), Some(json!(false)));
    assert_eq!(pending(&events, SESSION), Some(json!(false)));
    run.finish().await;
}

fn deep_status(events: &[Value]) -> Option<Value> {
    let mut subagents = rows(events, "subagent.updated");
    subagents.retain(|event| event["subagent"]["title"] == "Deep");
    subagents
        .pop()
        .map(|event| event["subagent"]["status"].clone())
}

// TS: "stops a foreground subagent's background subagent after the turn ended"
#[tokio::test]
async fn stops_a_nested_background_subagent_after_the_turn() {
    let entries = all([
        nested_launch(),
        interrupted(DEEP),
        vec![
            execution(DEEP, "interrupted"),
            deep_report("cancelled"),
            execution(MIDDLE, "started"),
        ],
        interrupted(MIDDLE),
        vec![
            execution(MIDDLE, "interrupted"),
            execution(SESSION, "started"),
        ],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    let events = run.ended(1).await;
    assert_eq!(events.last().unwrap()["status"], "completed");
    assert_eq!(deep_status(&events), Some(json!("running")));
    assert!(run.has_background(&thread).await);
    run.stop(&thread, &turn_id(), true).await.unwrap();
    run.offers(1).await;
    let events = run.until(|_| true).await;
    assert_eq!(deep_status(&events), Some(json!("interrupted")));
    assert!(
        child_turns(&events, MIDDLE)
            .iter()
            .all(|(turn, _)| turn == "1")
    );
    run.finish().await;
}

// TS: "stops the turn a foreground subagent runs to answer its background subagent"
#[tokio::test]
async fn stops_the_turn_a_subagent_runs_for_a_nested_report() {
    let entries = all([
        nested_launch(),
        vec![
            execution(DEEP, "succeeded"),
            deep_report("completed"),
            execution(MIDDLE, "started"),
            text_ended(MIDDLE, "msg_assistant_answer", "Noted."),
        ],
        interrupted(MIDDLE),
        vec![execution(MIDDLE, "interrupted")],
    ]);
    let (run, thread) = Run::resumed(entries, Options::default()).await;
    run.start(turn_input(&thread)).await.unwrap();
    let second = |events: &[Value], status: &str| {
        child_turns(events, MIDDLE).last() == Some(&("2".to_owned(), status.to_owned()))
    };
    let events = run.until(|events| second(events, "running")).await;
    assert_eq!(deep_status(&events), Some(json!("completed")));
    assert!(run.has_background(&thread).await);
    run.stop(&thread, &turn_id(), true).await.unwrap();
    run.until(|events| second(events, "interrupted")).await;
    assert!(!run.has_background(&thread).await);
    run.finish().await;
}

// TS: "settles %s native image tasks when reconnect attempts fail"
#[tokio::test]
async fn failed_reconnects_settle_the_image_tasks() {
    for child in [false, true] {
        let session_id = if child { CHILD } else { SESSION };
        let job = json!({ "jobID": "image_lost", "path": "/tmp/image", "model": "test/image" });
        let started = json!({ "name": "experimental_image_generate" });
        let started = tool_of(session_id, "call-image-lost", started);
        let mut ending = Vec::new();
        if child {
            ending.push(execution(CHILD, "succeeded"));
        }
        ending.extend([execution(SESSION, "succeeded"), Entry::Exit]);
        let entries = all([
            if child {
                let mut entries = background_launch(CHILD);
                entries.push(execution(CHILD, "started"));
                entries
            } else {
                prompted()
            },
            vec![
                event("session.tool.input.started", started),
                returned(session_id, "call-image-lost", "Launched", job),
            ],
            ending,
        ]);
        let mut options = Options::external();
        options.timeouts.reconnect_delay = Duration::from_millis(5);
        let (run, thread) = Run::resumed(entries, options).await;
        run.start(turn_input(&thread)).await.unwrap();
        let native_id = if child {
            format!("{CHILD}:call-image-lost")
        } else {
            "call-image-lost".to_owned()
        };
        let events = run
            .until(|events| {
                let items = items(events, &native_id);
                items.last().is_some_and(|item| item["status"] == "failed") && roster_empty(events)
            })
            .await;
        assert!(lists(&events, "image_lost"));
        assert_eq!(
            root_thread(&events).unwrap()["pendingBackgroundWork"],
            false
        );
        assert!(!run.has_background(&thread).await);
    }
}
