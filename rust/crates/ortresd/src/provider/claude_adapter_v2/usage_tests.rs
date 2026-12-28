//! Context and token usage, compaction and prompt suggestions: the cases of
//! `ClaudeAdapterV2.test.ts` named in each comment.

use std::path::Path;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::adapter_tests::{custom_home, write};
use super::test_harness::*;
use crate::provider::drivers::claude_driver::ClaudeDriverSettings;

async fn started() -> Harness {
    start_with(Options::default(), "Continue.").await
}

fn usage(input: u64, output: u64) -> Value {
    json!({
        "input_tokens": input,
        "output_tokens": output,
        "cache_creation_input_tokens": 0,
        "cache_read_input_tokens": 0,
    })
}

fn stream(event: Value) -> Value {
    json!({
        "type": "stream_event",
        "event": event,
        "parent_tool_use_id": null,
        "uuid": "usage-stream-frame",
        "session_id": NATIVE_SESSION,
    })
}

fn message_start(id: &str, usage: Value) -> Value {
    stream(json!({ "type": "message_start", "message": { "id": id, "usage": usage } }))
}

fn message_delta(stop_reason: Value, usage: Value) -> Value {
    stream(json!({
        "type": "message_delta",
        "delta": { "stop_reason": stop_reason, "stop_sequence": null },
        "usage": usage,
    }))
}

fn snapshot(id: &str, uuid: &str, usage: Value) -> Value {
    let mut frame = assistant_frame(uuid, "Working.");
    frame["message"]["id"] = json!(id);
    frame["message"]["usage"] = usage;
    frame
}

fn boundary(trigger: &str, before: u64, after: u64) -> Value {
    let metadata = json!({ "trigger": trigger, "pre_tokens": before, "post_tokens": after });
    system_frame(
        "compact_boundary",
        &format!("boundary-{before}"),
        json!({ "compact_metadata": metadata }),
    )
}

fn status(fields: Value) -> Value {
    system_frame("status", "status", fields)
}

/// The context reports of the turns, in the order they came.
fn contexts(harness: &Harness) -> Vec<Value> {
    harness
        .events_of("provider_turn.updated")
        .iter()
        .map(|event| event["providerTurn"]["tokenUsage"].clone())
        .filter(|usage| !usage.is_null())
        .collect()
}

fn context_field(harness: &Harness, name: &str) -> Vec<Value> {
    contexts(harness)
        .iter()
        .map(|usage| usage[name].clone())
        .collect()
}

fn used(harness: &Harness) -> Vec<Value> {
    context_field(harness, "usedTokens")
}

fn reported_window(window: u64) -> Value {
    json!({ "modelUsage": { "gateway-model": {
        "inputTokens": 9_667,
        "outputTokens": 2,
        "cacheReadInputTokens": 0,
        "cacheCreationInputTokens": 0,
        "webSearchRequests": 0,
        "costUSD": 0,
        "contextWindow": window,
        "maxOutputTokens": 32_000,
    } } })
}

/// The turn on a model the catalog does not have.
fn on_gateway(turn: Value) -> Value {
    with(
        turn,
        json!({ "modelSelection": { "model": "gateway-model", "options": [] } }),
    )
}

// 10768 "keeps the measured context when a usage limit ends the turn"
#[tokio::test(start_paused = true)]
async fn a_usage_limit_keeps_the_measured_context() {
    let harness = started().await;
    let limited = "You've hit your session limit";
    // The CLI answers a 429 with a frame of its own that reports no usage.
    let mut local = snapshot("local", "local", usage(0, 0));
    local["message"]["model"] = json!("<synthetic>");
    local["message"]["content"] = json!([{ "type": "text", "text": limited }]);
    local["error"] = json!("rate_limit");
    harness
        .offer_all([
            assistant_frame("working", "Working."),
            local,
            with(
                result_frame("failed", limited),
                json!({
                    "is_error": true,
                    "api_error_status": 429,
                    "terminal_reason": "api_error",
                }),
            ),
        ])
        .await;
    assert_eq!(harness.terminals()[0]["status"], "failed");
    assert_eq!(used(&harness), [json!(2)]);
}

// 10879 "measures Claude context from the last main-model pass in an advisor response"
#[tokio::test(start_paused = true)]
async fn measures_the_last_pass_of_the_main_model() {
    let harness = started().await;
    let pass = |read: u64, created: u64, output: u64| {
        json!({
            "type": "message",
            "input_tokens": 2,
            "cache_read_input_tokens": read,
            "cache_creation_input_tokens": created,
            "output_tokens": output,
        })
    };
    let advisor = |input: u64, output: u64| json!({ "type": "advisor_message", "input_tokens": input, "output_tokens": output });
    let passes = [
        pass(543_529, 214, 268),
        advisor(545_497, 3144),
        pass(543_743, 1008, 443),
    ];
    let total = json!({
        "input_tokens": 4,
        "cache_read_input_tokens": 1_087_272,
        "cache_creation_input_tokens": 1222,
        "output_tokens": 711,
        "iterations": passes,
    });
    let mut later = passes.to_vec();
    later.push(advisor(547_000, 25));
    let last = with(usage(0, 0), json!({ "iterations": later }));
    harness
        .offer_all([
            message_start("msg_advisor", usage(0, 0)),
            message_delta(json!("end_turn"), total),
            snapshot("msg_snapshot_only", "snapshot-only", last),
        ])
        .await;
    assert_eq!(harness.finish("done").await, "completed");
    assert_eq!(used(&harness), [json!(545_196), json!(545_196)]);
}

// 10949 "reports context from final stream usage when the request starts at zero"
#[tokio::test(start_paused = true)]
async fn reports_the_final_usage_of_a_stream_that_starts_at_zero() {
    let harness = started().await;
    let mut child = message_delta(json!("tool_use"), usage(999_999, 9));
    child["parent_tool_use_id"] = json!("child-tool");
    let unknown = json!({ "input_tokens": null, "output_tokens": 12 });
    harness
        .offer_all([
            message_start("msg_first", usage(0, 0)),
            snapshot("msg_first", "first", usage(0, 0)),
            child,
            message_delta(json!("tool_use"), usage(37_939, 184)),
            snapshot("msg_first", "first-again", usage(0, 0)),
            message_start("msg_second", usage(0, 0)),
            snapshot("msg_second", "second", usage(0, 0)),
            message_delta(json!("end_turn"), unknown),
        ])
        .await;
    assert_eq!(harness.finish("done").await, "completed");
    assert_eq!(used(&harness), [json!(38_123)]);
}

// 11012 "ignores empty stream usage frames and accepts partial usage deltas from proxies"
#[tokio::test(start_paused = true)]
async fn accepts_the_partial_usage_of_proxies() {
    let harness = started().await;
    harness
        .offer_all([
            message_start("msg_empty_first", json!({})),
            snapshot("msg_empty_first", "first", json!({})),
            message_delta(json!("tool_use"), json!({ "input_tokens": 12_345 })),
            message_start("msg_empty_second", json!({})),
            snapshot(
                "msg_empty_second",
                "second",
                json!({ "input_tokens": 12_500 }),
            ),
            message_delta(json!("end_turn"), json!({ "output_tokens": 80 })),
            message_start("msg_null_usage", Value::Null),
            message_delta(
                json!("end_turn"),
                json!({ "input_tokens": 12_600, "output_tokens": 40 }),
            ),
            snapshot("msg_null_usage", "third", json!({})),
        ])
        .await;
    assert_eq!(harness.finish("done").await, "completed");
    let reports: Vec<Value> = contexts(&harness)
        .iter()
        .map(|usage| {
            json!([
                usage["usedTokens"],
                usage["inputTokens"],
                usage["outputTokens"],
                usage["cachedInputTokens"],
            ])
        })
        .collect();
    assert_eq!(
        reports,
        [
            json!([12_345, 12_345, 0, 0]),
            json!([12_500, 12_500, 0, 0]),
            json!([12_580, 12_500, 80, 0]),
            json!([12_640, 12_600, 40, 0]),
        ]
    );
}

// 11096 "measures a model outside the catalog against the window Claude reports"
#[tokio::test(start_paused = true)]
async fn measures_an_unknown_model_against_its_reported_window() {
    let harness = Harness::new().await;
    let selection = decode(json!({ "instanceId": super::DRIVER, "model": "gateway-model" }));
    let window = || harness.session.get_model_context_window(&selection, None);
    assert_eq!(window(), None);
    let turn = on_gateway(harness.turn("card", 1, "Continue."));
    harness.start(turn).await.unwrap();
    harness
        .offer_all([
            message_start("msg_gateway", usage(9_667, 2)),
            with(result_frame("ok", "OK"), reported_window(1_048_576)),
        ])
        .await;
    assert_eq!(harness.terminals()[0]["status"], "completed");
    assert_eq!(
        context_field(&harness, "maxTokens"),
        [Value::Null, json!(1_048_576)]
    );
    assert_eq!(window(), Some(1_048_576));
}

// 11157 "asks Claude for suggestions only on threads a person drives (%s)" (4 cases)
#[tokio::test(start_paused = true)]
async fn only_threads_a_person_drives_get_suggestions() {
    let parent = "thread-claude-suggestion-parent";
    let cases = [
        ("root", json!({}), true),
        ("mcp", json!({ "delegatedFrom": null }), true),
        (
            "subagent",
            json!({ "lineage": {
                "parentThreadId": parent,
                "relationshipToParent": "subagent",
                "rootThreadId": parent,
            } }),
            false,
        ),
        (
            "remote",
            json!({ "delegatedFrom": {
                "environmentId": "environment-claude-suggestion-parent",
                "threadId": parent,
                "title": "Parent",
            } }),
            false,
        ),
    ];
    for (lineage, app_thread, offered) in cases {
        let harness = Harness::with(Options {
            prompt_suggestions: true,
            ..Options::default()
        })
        .await;
        let turn = with(
            harness.turn("card", 1, "Add a subtract function."),
            json!({ "appThread": app_thread }),
        );
        harness.start(turn).await.unwrap();
        harness.finish("done").await;
        assert_eq!(harness.options()["promptSuggestions"], offered, "{lineage}");
        if !offered {
            continue;
        }
        harness
            .offer(json!({
                "type": "prompt_suggestion",
                "suggestion": "  add tests for subtract\n",
                "uuid": "suggestion",
                "session_id": NATIVE_SESSION,
            }))
            .await;
        assert_eq!(
            harness.events_of("prompt_suggestion.updated"),
            [json!({
                "type": "prompt_suggestion.updated",
                "driver": super::DRIVER,
                "threadId": THREAD,
                "runId": "run-card",
                "text": "add tests for subtract",
            })]
        );
    }
}

// 11252 "merges cumulative stream usage into the message_start counts"
#[tokio::test(start_paused = true)]
async fn merges_cumulative_usage_into_the_first_counts() {
    let settings = ClaudeDriverSettings {
        auto_compact_window: "150000".to_owned(),
        ..ClaudeDriverSettings::default()
    };
    let harness = start_with(
        Options {
            settings,
            ..Options::default()
        },
        "Continue.",
    )
    .await;
    let cached = |input: u64, output: u64, created: u64| {
        json!({
            "input_tokens": input,
            "output_tokens": output,
            "cache_creation_input_tokens": created,
            "cache_read_input_tokens": 1_000,
        })
    };
    let first = cached(10, 1, 200);
    let partial = |output: u64| json!({ "input_tokens": null, "output_tokens": output });
    harness
        .offer_all([
            message_start("msg_native", first.clone()),
            snapshot("msg_native", "one", first.clone()),
            message_delta(Value::Null, partial(20)),
            message_delta(json!("end_turn"), cached(25, 50, 0)),
            snapshot("msg_native", "two", first.clone()),
            boundary("auto", 1_075, 400),
            snapshot("msg_native", "three", first),
            message_delta(json!("end_turn"), partial(60)),
        ])
        .await;
    assert_eq!(harness.finish("done").await, "completed");
    assert_eq!(json!(used(&harness)), json!([1_211, 1_230, 1_075, 400]));
    assert_eq!(
        json!(context_field(&harness, "autoCompactThreshold")),
        json!([117_000, 117_000, 117_000, 117_000])
    );
}

struct Threshold {
    window: &'static str,
    model: &'static str,
    user: Option<&'static str>,
    project: Option<&'static str>,
    launch_args: &'static str,
    environment: Option<(&'static str, &'static str)>,
    expected: Option<u64>,
}

const OPUS: Threshold = Threshold {
    window: "",
    model: "claude-opus-5-5",
    user: None,
    project: None,
    launch_args: "",
    environment: None,
    expected: None,
};

// 11334 "ignores stale snapshots after compaction and reports threshold $autoCompactWindow for
// $model" (22 cases)
#[tokio::test(start_paused = true)]
async fn reports_when_claude_compacts() {
    const USER: Option<&str> = Some(r#"{"autoCompactWindow":500000}"#);
    let window = |window, model, expected| Threshold {
        window,
        model,
        expected,
        ..OPUS
    };
    let user = |user, expected| Threshold {
        user: Some(user),
        expected,
        ..OPUS
    };
    let project = |project, expected| Threshold {
        user: USER,
        project: Some(project),
        expected,
        ..OPUS
    };
    let cases = [
        window("", "claude-sonnet-4-6", None),
        window("150000", "claude-sonnet-4-6", Some(117_000)),
        window("200000", "claude-sonnet-4-6", None),
        window("650000", "claude-sonnet-4-6", None),
        window("650000", "uncatalogued-model", Some(617_000)),
        user(r#"{"autoCompactWindow":500000}"#, Some(467_000)),
        Threshold {
            window: "300000",
            user: USER,
            expected: Some(267_000),
            ..OPUS
        },
        project(r#"{"autoCompactWindow":400000}"#, Some(367_000)),
        user(
            r#"{"autoCompactWindow":500000,"modelSettings":{"claude-opus-5-5":{"autoCompactWindow":450000}}}"#,
            Some(417_000),
        ),
        project(
            r#"{"modelSettings":{"claude-opus-5-5":{"autoCompactWindow":"auto"}}}"#,
            None,
        ),
        Threshold {
            user: USER,
            launch_args: r#"--settings '{"autoCompactWindow":350000}'"#,
            expected: Some(317_000),
            ..OPUS
        },
        user(r#"{"autoCompactWindow":"invalid"}"#, None),
        user(r#"{"autoCompactWindow":500000,}"#, None),
        user(r#"{/* invalid */ "autoCompactWindow":500000}"#, None),
        user(
            r#"{"autoCompactWindow":500000,"modelSettings":null}"#,
            Some(467_000),
        ),
        project(r#"{"autoCompactWindow":"auto"}"#, Some(467_000)),
        project(r#"{"autoCompactWindow":50000}"#, Some(467_000)),
        user(
            r#"{"autoCompactWindow":500000,"modelSettings":{"claude-opus-5-5":{"autoCompactWindow":50000}}}"#,
            Some(467_000),
        ),
        user(
            r#"{"env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":"300000"}}"#,
            Some(267_000),
        ),
        Threshold {
            environment: Some(("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "300000")),
            expected: Some(267_000),
            ..OPUS
        },
        user(
            r#"{"autoCompactWindow":400000,"autoCompactEnabled":false}"#,
            None,
        ),
        Threshold {
            window: "400000",
            environment: Some(("DISABLE_AUTO_COMPACT", "1")),
            ..OPUS
        },
    ];
    for (index, case) in cases.into_iter().enumerate() {
        let home = tempfile::tempdir().unwrap();
        let directory = tempfile::tempdir().unwrap();
        if let Some(user) = case.user {
            write(home.path().join("settings.json"), user);
        }
        if let Some(project) = case.project {
            write_project_settings(directory.path(), project);
        }
        let harness = Harness::with(Options {
            settings: ClaudeDriverSettings {
                auto_compact_window: case.window.to_owned(),
                launch_args: case.launch_args.to_owned(),
                ..custom_home(home.path())
            },
            environment: case
                .environment
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .into_iter()
                .collect(),
            ..Options::default()
        })
        .await;
        let turn = with(
            harness.turn("card", 1, "Continue."),
            json!({
                "modelSelection": { "model": case.model },
                "runtimePolicy": runtime_policy(&directory.path().to_string_lossy()),
            }),
        );
        harness.start(turn).await.unwrap();
        harness
            .offer_all([
                snapshot("msg_fallback", "one", usage(1_000, 75)),
                boundary("auto", 1_075, 400),
                snapshot("msg_fallback", "two", usage(1_000, 75)),
                // A new request after the boundary reports the compacted context.
                snapshot("msg_after", "three", usage(450, 10)),
            ])
            .await;
        assert_eq!(harness.finish("done").await, "completed");
        assert_eq!(json!(used(&harness)), json!([1_075, 400, 460]));
        assert_eq!(
            context_field(&harness, "autoCompactThreshold"),
            vec![json!(case.expected); 3],
            "case {index}"
        );
    }
}

fn write_project_settings(project: &Path, settings: &str) {
    write(project.join(".claude").join("settings.json"), settings);
}

// 11629 "reports the settings directory of a reused Claude query"
#[tokio::test(start_paused = true)]
async fn a_reused_process_keeps_its_settings_directory() {
    let home = tempfile::tempdir().unwrap();
    let harness = Harness::with(Options {
        settings: custom_home(home.path()),
        ..Options::default()
    })
    .await;
    let projects = [150_000, 180_000].map(|window| {
        let project = tempfile::tempdir().unwrap();
        let settings = json!({ "autoCompactWindow": window }).to_string();
        write_project_settings(project.path(), &settings);
        project
    });
    for (ordinal, project) in (1..).zip(&projects) {
        let turn = with(
            harness.turn(&format!("cwd-{ordinal}"), ordinal, "Continue."),
            json!({ "runtimePolicy": runtime_policy(&project.path().to_string_lossy()) }),
        );
        harness.start(turn).await.unwrap();
        let id = format!("msg_cwd_{ordinal}");
        harness.offer(snapshot(&id, &id, usage(1_000, 10))).await;
        let result = format!("done-{ordinal}");
        assert_eq!(harness.finish(&result).await, "completed");
    }
    assert_eq!(harness.processes(), 1);
    assert_eq!(
        json!(context_field(&harness, "autoCompactThreshold")),
        json!([117_000, 117_000])
    );
}

// 12060 "runs native compaction and keeps its context watermark separate from billed usage"
#[tokio::test(start_paused = true)]
async fn native_compaction_is_not_billed_as_context() {
    let harness = Harness::new().await;
    let billed = json!({ "modelUsage": { "gateway-model": {
        "inputTokens": 1,
        "outputTokens": 1,
    } } });
    let turn = on_gateway(harness.turn("card", 1, " /COMPACT "));
    let compacting = harness.session.compact_thread(decode(turn)).unwrap();
    compacting.await.unwrap();
    harness.settle().await;
    harness.offer(boundary("manual", 1500, 400)).await;
    harness
        .offer(with(
            result_frame("compacted", "Compacted conversation."),
            with(reported_window(200_000), billed),
        ))
        .await;
    assert_eq!(harness.offered()[0]["message"]["content"], "/compact");
    let compaction = &harness.items("compaction")[0];
    assert_eq!(compaction["beforeTokenCount"], 1500);
    assert_eq!(compaction["afterTokenCount"], 400);
    assert_eq!(compaction["status"], "completed");
    assert!(used(&harness).contains(&json!(400)));
    assert_eq!(
        context_field(&harness, "maxTokens"),
        [Value::Null, json!(200_000)]
    );
    assert_eq!(harness.terminals().len(), 1);
    let completed = harness.events_of("provider_turn.updated").pop().unwrap();
    assert_eq!(
        completed["providerTurn"]["turnTokenUsage"],
        json!({
            "usageScope": "main_agent",
            "usageStatus": "complete",
            "hasSubagents": false,
            "inputTokens": 1,
            "outputTokens": 1,
            "cachedInputTokens": 0,
            "cacheCreationTokens": 0,
            "otherUsage": { "inputTokens": 0, "outputTokens": 0 },
        })
    );
}

fn assert_same_item(later: &Value, earlier: &Value) {
    for kept in ["id", "ordinal", "startedAt"] {
        assert_eq!(later[kept], earlier[kept], "{kept}");
    }
}

fn assert_next_item(later: &Value, earlier: &Value) {
    assert_ne!(later["id"], earlier["id"]);
    assert!(later["ordinal"].as_f64() > earlier["ordinal"].as_f64());
}

// 12165 "shows automatic compaction before its boundary and completes the same item"
#[tokio::test(start_paused = true)]
async fn automatic_compaction_is_one_item() {
    let harness = start_with(Options::default(), "Continue working.").await;
    let compacting = |uuid: &str| system_frame("status", uuid, json!({ "status": "compacting" }));
    harness.offer(compacting("first")).await;
    harness.offer(compacting("repeated")).await;
    let items = harness.items("compaction");
    assert_eq!(items.len(), 1);
    let running = &items[0];
    assert_eq!(running["status"], "running");
    assert!(running["completedAt"].is_null());
    assert!(!running["startedAt"].is_null());

    harness.advance(1).await;
    let success = json!({ "status": null, "compact_result": "success" });
    harness.offer(status(success)).await;
    let items = harness.items("compaction");
    assert_eq!(items.len(), 2);
    let reported = &items[1];
    assert_eq!(reported["id"], running["id"]);
    assert_eq!(reported["status"], "completed");
    assert!(reported["afterTokenCount"].is_null());
    assert_eq!(harness.terminals(), Vec::<Value>::new());

    harness.advance(1).await;
    harness.offer(boundary("auto", 1500, 400)).await;
    let items = harness.items("compaction");
    assert_eq!(items.len(), 3);
    let completed = &items[2];
    assert_same_item(completed, running);
    assert_eq!(completed["status"], "completed");
    assert_eq!(completed["beforeTokenCount"], 1500);
    assert_eq!(completed["afterTokenCount"], 400);
    assert_eq!(completed["completedAt"], reported["completedAt"]);

    harness.offer(boundary("manual", 2000, 500)).await;
    harness.offer(compacting("next")).await;
    let items = harness.items("compaction");
    assert_eq!(items.len(), 5);
    let boundary_only = &items[3];
    assert_eq!(boundary_only["status"], "completed");
    assert_next_item(boundary_only, completed);
    assert_eq!(boundary_only["beforeTokenCount"], 2000);
    assert_eq!(boundary_only["afterTokenCount"], 500);
    assert_eq!(items[4]["status"], "running");
    assert_next_item(&items[4], boundary_only);

    let unrelated = json!({ "status": null, "permissionMode": "default" });
    harness.offer(status(unrelated)).await;
    assert_eq!(harness.items("compaction"), items);

    let mut running = items[4].clone();
    let failed = json!({
        "status": null,
        "compact_result": "failed",
        "compact_error": "Temporary compaction failure.",
    });
    for (outcome, settles, title, count) in [
        (failed, "failed", "Context compaction failed", 6),
        (
            json!({ "status": null }),
            "interrupted",
            "Context compaction stopped",
            8,
        ),
    ] {
        harness.offer(status(outcome)).await;
        let items = harness.items("compaction");
        assert_eq!(items.len(), count);
        let settled = items.last().unwrap();
        assert_same_item(settled, &running);
        assert_eq!(settled["status"], settles);
        assert_eq!(settled["title"], title);
        assert!(!settled["completedAt"].is_null());
        assert_eq!(harness.terminals(), Vec::<Value>::new());
        harness.offer(compacting(&format!("after-{settles}"))).await;
        let retried = harness.items("compaction");
        assert_eq!(retried.len(), count + 1);
        running = retried.last().unwrap().clone();
        assert_eq!(running["status"], "running");
        assert_next_item(&running, settled);
    }
    harness.offer(boundary("auto", 3000, 600)).await;
    let items = harness.items("compaction");
    assert_eq!(items.len(), 10);
    assert_same_item(&items[9], &running);
    assert_eq!(items[9]["status"], "completed");
    assert_eq!(items[9]["beforeTokenCount"], 3000);
    assert_eq!(items[9]["afterTokenCount"], 600);
    harness.finish("done").await;
    assert_eq!(harness.items("compaction"), items);
}

// 12397 "settles unfinished compaction before the $outcome terminal receipt" (4 cases)
#[tokio::test(start_paused = true)]
async fn an_unfinished_compaction_settles_with_its_turn() {
    for (outcome, turn, item) in [
        ("result", "completed", "failed"),
        ("interrupt", "interrupted", "interrupted"),
        ("interrupt_aborted", "interrupted", "interrupted"),
        ("query_exit", "failed", "failed"),
    ] {
        let mut options = Options::default();
        if outcome == "interrupt_aborted" {
            // The CLI reports the aborted compaction as failed.
            options.answer = std::sync::Arc::new(|request| match request["subtype"].as_str() {
                Some("interrupt") => Reply::After(status(json!({
                    "status": null,
                    "compact_result": "failed",
                    "compact_error": "API Error: Request was aborted.",
                }))),
                _ => Reply::Success(json!({})),
            });
        }
        let harness = start_with(options, "Continue.").await;
        harness
            .offer(status(json!({ "status": "compacting" })))
            .await;
        match outcome {
            "query_exit" => harness.offer(Value::Null).await,
            "result" => {
                harness
                    .offer(result_frame("stopped", "Stopped before the boundary."))
                    .await;
            }
            _ => {
                harness.interrupt("card", false).await.unwrap();
                harness.settle().await;
            }
        }
        assert_eq!(harness.terminals()[0]["status"], turn, "{outcome}");
        let updates = harness.items("compaction");
        assert_eq!(updates.len(), 2, "{outcome}");
        let (running, settled) = (&updates[0], &updates[1]);
        assert_eq!(running["status"], "running");
        assert_eq!(settled["status"], item, "{outcome}");
        let title = if item == "failed" {
            "Context compaction failed"
        } else {
            "Context compaction stopped"
        };
        assert_eq!(settled["title"], title);
        if outcome == "interrupt_aborted" {
            assert!(settled["summary"].is_null());
        }
        assert_same_item(settled, running);
        assert!(!settled["completedAt"].is_null());
    }
}
