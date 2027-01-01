//! Usage limits, API errors and retries that fail a turn: the cases of `ClaudeAdapterV2.test.ts`
//! named in each comment.

use std::sync::Arc;
use std::time::Duration;

use ortres_provider::claude_result_failure::iso_from_epoch_ms;
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::adapter_tests::write;
use super::lock;
use super::test_harness::*;
use super::wake_tests::error_frame;

async fn started() -> Harness {
    start_with(Options::default(), "Continue.").await
}

fn limit_event(info: Value) -> Value {
    json!({
        "type": "rate_limit_event",
        "rate_limit_info": info,
        "uuid": "rate-limit",
        "session_id": NATIVE_SESSION,
    })
}

fn failed_result(result: &str, status: u64) -> Value {
    with(
        result_frame("failed", result),
        json!({ "is_error": true, "api_error_status": status, "terminal_reason": "api_error" }),
    )
}

fn compaction(settled: Value) -> [Value; 2] {
    [
        system_frame("status", "compacting", json!({ "status": "compacting" })),
        system_frame(
            "status",
            "compacted",
            with(json!({ "status": null }), settled),
        ),
    ]
}

/// The failure of the only turn that ended.
fn failure(harness: &Harness) -> Value {
    let mut terminals = harness.terminals();
    assert_eq!(terminals.len(), 1);
    assert_eq!(terminals[0]["status"], "failed");
    terminals[0]["failure"].take()
}

fn without_reason(mut result: Value) -> Value {
    result.as_object_mut().unwrap().remove("terminal_reason");
    result
}

// 9370 "announces usage-limit pauses once per window and again on a new turn"
#[tokio::test(start_paused = true)]
async fn announces_a_usage_limit_once_per_window() {
    let harness = started().await;
    let resets_at = harness.now() / 1000 + 7_200;
    let limit = |window: &str| {
        limit_event(json!({
            "status": "rejected",
            "rateLimitType": window,
            "resetsAt": resets_at,
        }))
    };
    harness.offer(limit("five_hour")).await;
    assert_eq!(
        harness.items("system_notice")[0]["message"],
        "Claude usage limit reached. This turn is paused until the 5-hour limit resets in 2h."
    );
    assert_eq!(harness.terminals(), Vec::<Value>::new());
    for window in ["five_hour", "seven_day", "five_hour"] {
        harness.offer(limit(window)).await;
    }
    harness.finish("recovered").await;
    assert_eq!(harness.items("system_notice").len(), 2);
    harness.user_turn("next", 2, "Continue.").await;
    harness.offer(limit("five_hour")).await;
    harness.finish("done").await;
    let notices = harness.items("system_notice");
    assert_eq!(notices.len(), 3);
    assert_ne!(notices[0]["id"], notices[2]["id"]);
}

// `onUsageLimits`: the limits a turn reports reach the driver, scoped to their window.
#[tokio::test(start_paused = true)]
async fn hands_the_driver_the_limits_a_turn_reports() {
    let harness = started().await;
    let checked_at = iso_from_epoch_ms(harness.now());
    harness
        .offer(limit_event(json!({
            "status": "allowed_warning",
            "rateLimitType": "five_hour",
            "utilization": 0.5,
            "resetsAt": harness.now() / 1000 + 7_200,
        })))
        .await;
    let reports = std::mem::take(&mut lock(&harness.seen).usage_limits);
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].checked_at, checked_at);
    assert_eq!(reports[0].complete, None);
    assert_eq!(reports[0].windows.len(), 1);
    assert_eq!(reports[0].windows[0].id, "five_hour");
}

// 9444 "keeps a later future-window event-supplied Claude reset over the embedded reset"
#[tokio::test(start_paused = true)]
async fn keeps_the_later_of_two_resets() {
    let harness = started().await;
    let info = |window: &str, resets_at: u64| json!({ "status": "rejected", "rateLimitType": window, "resetsAt": resets_at });
    harness
        .offer_all([
            limit_event(info("future_window", 1_791_807_600)),
            error_frame(
                "limited",
                "rate_limit",
                json!({ "rate_limit_info": info("five_hour", 1_791_804_000) }),
            ),
            failed_result("Usage limit reached.", 429),
        ])
        .await;
    let failure = failure(&harness);
    assert_eq!(failure["class"], "usage_limit");
    assert_eq!(failure["resetAt"], "2026-10-12T12:20:00.000Z");
}

// 61707 "a credits error does not snooze or count down"
#[tokio::test(start_paused = true)]
async fn a_credits_error_does_not_hold_the_thread() {
    let wordings = [
        "API Error: Usage credits required for 1M context \u{b7} turn on usage credits at https://claude.ai/settings/usage?from=cc_cli_limit_message (they take effect in a new session)",
        "API Error: Request rejected (429) \u{b7} Usage credits are required for long context requests. (retry after 2s)",
    ];
    for wording in wordings {
        let harness = started().await;
        let resets_at = harness.now() / 1000 + 7_200;
        harness
            .offer_all([
                limit_event(json!({
                    "status": "rejected",
                    "rateLimitType": "five_hour",
                    "errorCode": "credits_required",
                    "resetsAt": resets_at,
                })),
                failed_result(wording, 429),
            ])
            .await;
        assert_eq!(harness.items("system_notice"), Vec::<Value>::new());
        let failure = failure(&harness);
        assert_eq!(failure["class"], "provider_error");
        assert_eq!(
            failure["message"],
            "Claude requires usage credits for the 1M context window. Turn on usage credits or switch to the 200K context window and start a new thread."
        );
        assert!(failure.get("resetAt").is_none());
        assert!(failure.get("retryable").is_none_or(Value::is_null));
    }
}

struct ApiError {
    result: String,
    changes: Value,
    installed: Option<(&'static str, &'static str)>,
    expected: String,
}

fn api_error(result: impl Into<String>, changes: Value, expected: impl Into<String>) -> ApiError {
    ApiError {
        result: result.into(),
        changes,
        installed: None,
        expected: expected.into(),
    }
}

// 9504 "reports terminal API error text for $name" (11 cases)
#[tokio::test(start_paused = true)]
async fn reports_the_text_of_a_terminal_api_error() {
    let long = "x".repeat(440);
    let secret = "synthetic-secret".repeat(100);
    let redacted = format!(r#"API Error: 400 {long} {{"token":"[REDACTED]"}} "#);
    let cut = "x".repeat(484);
    let outdated = "API Error: 400 Claude Code 2.1.280 does not support this model; version 2.1.290 or newer is required. Run 'claude update', or update the Claude desktop app, then try again.";
    let gateway = "https://gateway.example.test/v1";
    let version = |base_url, installed, expected: &str| ApiError {
        installed: Some((base_url, installed)),
        ..api_error(outdated, json!({}), expected)
    };
    let cases = [
        api_error(
            "  API Error: 400 Request rejected by a safeguard.\n",
            json!({ "is_error": false }),
            "API Error: 400 Request rejected by a safeguard.",
        ),
        api_error(
            format!(
                r#"API Error: 400 {long} {{"token":"{secret}"}} {}"#,
                "y".repeat(100)
            ),
            json!({}),
            format!("{redacted}{}", "y".repeat(500 - redacted.len())),
        ),
        api_error(
            format!("API Error: 400 {cut}\u{1F680} rejected by the upstream provider"),
            json!({}),
            format!("API Error: 400 {cut}"),
        ),
        api_error(
            "I found three files.",
            json!({}),
            "Claude gave up after repeated API errors.",
        ),
        api_error(
            "API Error: 400 Request rejected.",
            json!({
                "errors": ["[ede_diagnostic] internal detail", "Tool execution failed: EACCES"],
            }),
            "Tool execution failed: EACCES",
        ),
        api_error(
            "API Error: 529 Specific overload detail.",
            json!({ "api_error_status": 529 }),
            "Claude API is overloaded (529). Try again shortly.",
        ),
        api_error(
            "API Error: 429 Specific rate limit detail.",
            json!({ "api_error_status": 429 }),
            "Claude API rate limit reached. Try again later.",
        ),
        api_error(
            "API Error: 400 Request rejected.",
            json!({ "terminal_reason": "prompt_too_long" }),
            "Claude stopped: the prompt exceeds the model's context window. Run /compact or start a new thread.",
        ),
        version(
            gateway,
            "2.1.322",
            "The custom API endpoint gateway.example.test reported Claude Code 2.1.280, but this session runs Claude Code 2.1.322. Running claude update will not fix this; the endpoint or a proxy behind it rewrote the version.",
        ),
        version("", "2.1.322", outdated),
        version(gateway, "2.1.285", outdated),
    ];
    for case in cases {
        let mut environment = Vec::new();
        if let Some((base_url, _)) = case.installed
            && !base_url.is_empty()
        {
            environment.push(("ANTHROPIC_BASE_URL".to_owned(), base_url.to_owned()));
        }
        let harness = start_with(
            Options {
                environment,
                ..Options::default()
            },
            "Continue.",
        )
        .await;
        if let Some((_, installed)) = case.installed {
            harness
                .offer(system_frame(
                    "init",
                    "init",
                    json!({ "claude_code_version": installed }),
                ))
                .await;
        }
        harness
            .offer(with(failed_result(&case.result, 400), case.changes.clone()))
            .await;
        let status = case.changes["api_error_status"].as_u64().unwrap_or(400);
        let failure = failure(&harness);
        assert_eq!(failure["message"], case.expected);
        assert_eq!(failure["code"], format!("api_error_{status}"));
        let class = if status == 429 {
            "usage_limit"
        } else {
            "provider_error"
        };
        assert_eq!(failure["class"], class);
    }
}

// The endpoint of 9504 can also come from the user's Claude settings.
#[tokio::test(start_paused = true)]
async fn names_the_endpoint_of_the_settings_file() {
    let home = tempfile::tempdir().unwrap();
    write(
        home.path().join("settings.json"),
        r#"{"env":{"ANTHROPIC_BASE_URL":"https://settings.example.test"}}"#,
    );
    let harness = start_with(
        Options {
            environment: claude_home(home.path()),
            ..Options::default()
        },
        "Continue.",
    )
    .await;
    harness
        .offer(system_frame(
            "init",
            "init",
            json!({ "claude_code_version": "2.1.322" }),
        ))
        .await;
    let outdated = "API Error: 400 Claude Code 2.1.280 does not support this model; version 2.1.290 or newer is required. Run 'claude update', or update the Claude desktop app, then try again.";
    harness.offer(failed_result(outdated, 400)).await;
    let message = failure(&harness)["message"].clone();
    assert!(
        message
            .as_str()
            .unwrap()
            .starts_with("The custom API endpoint settings.example.test reported"),
        "{message}"
    );
}

// 9650 "names an expired Claude login instead of the terminal API error"
#[tokio::test(start_paused = true)]
async fn names_an_expired_login() {
    let config = "/synthetic/Claude config";
    let cwd = if cfg!(windows) {
        "C:\\synthetic\\project"
    } else {
        "/synthetic/project"
    };
    let harness = Harness::with(Options {
        environment: claude_home(std::path::Path::new(config)),
        ..Options::default()
    })
    .await;
    let turn = with(
        harness.turn("card", 1, "Continue."),
        json!({ "runtimePolicy": { "cwd": cwd } }),
    );
    harness.start(turn).await.unwrap();
    harness
        .offer_all([
            error_frame("signed-out", "authentication_failed", Value::Null),
            with(
                result_frame("failed", "API Error: 401 Credentials expired."),
                json!({ "terminal_reason": "api_error" }),
            ),
        ])
        .await;
    let message = failure(&harness)["message"].as_str().unwrap().to_owned();
    assert!(message.contains("run `claude auth login`"), "{message}");
    assert!(message.contains(config), "{message}");
    assert!(message.contains(&json!(cwd).to_string()), "{message}");
    assert!(!message.contains("repeated API errors"), "{message}");
}

// 9705 "shows a 403 permission error instead of the login hint"
#[tokio::test(start_paused = true)]
async fn shows_a_permission_error_without_the_login_hint() {
    let harness = started().await;
    let shown = "Failed to authenticate. API Error: 403 Your organization does not have access to this model.";
    harness
        .offer_all([
            error_frame("denied", "authentication_failed", Value::Null),
            failed_result(shown, 403),
        ])
        .await;
    let failure = failure(&harness);
    assert_eq!(failure["message"], shown);
    assert_eq!(failure["code"], "api_error_403");
}

// 10257 "fails a /compact the usage limit stopped", "completes an unlimited failed /compact",
// "completes a successful limited /compact" and "completes a failed automatic compaction"
#[tokio::test(start_paused = true)]
async fn a_compaction_fails_its_turn_only_for_a_usage_limit() {
    let limit_error =
        "Error during compaction: You've hit your session limit · resets 5:20pm (Europe/Berlin).";
    let resets_at: i64 = 1_791_991_200;
    for (limited, succeeds, compact, status) in [
        (true, false, true, "failed"),
        (false, false, true, "completed"),
        (true, true, true, "completed"),
        (true, false, false, "completed"),
    ] {
        let name = format!("limited={limited} succeeds={succeeds} compact={compact}");
        let prompt = if compact { "/compact" } else { "Continue." };
        let harness = start_with(Options::default(), prompt).await;
        if limited {
            harness
                .offer(limit_event(json!({
                    "status": "rejected",
                    "rateLimitType": "five_hour",
                    "resetsAt": resets_at,
                })))
                .await;
        }
        let error = if limited {
            limit_error
        } else {
            "Not enough messages to compact."
        };
        harness
            .offer_all(compaction(if succeeds {
                json!({ "compact_result": "success" })
            } else {
                json!({ "compact_result": "failed", "compact_error": error })
            }))
            .await;
        harness
            .offer(system_frame(
                "informational",
                "notice",
                json!({
                    "content": "Compaction finished; turn continues.",
                    "level": "warning",
                }),
            ))
            .await;
        let updates = harness.items("compaction");
        assert_eq!(updates.len(), 2, "{name}");
        let (running, settled) = (&updates[0], &updates[1]);
        assert_eq!(running["status"], "running");
        let outcome = if succeeds { "completed" } else { "failed" };
        assert_eq!(settled["status"], outcome);
        let summary = (!succeeds).then(|| json!(error));
        assert_eq!(settled.get("summary").cloned(), summary);
        for kept in ["id", "ordinal", "startedAt"] {
            assert_eq!(settled[kept], running[kept]);
        }
        assert!(!settled["completedAt"].is_null());
        assert_eq!(harness.terminals(), Vec::<Value>::new());

        // A failed /compact reports success without a terminal reason.
        if compact {
            harness
                .offer(with(
                    assistant_frame("command-output", "Compacted."),
                    json!({
                        "local_command_source":
                            "<local-command-stdout>Compacted.</local-command-stdout>",
                    }),
                ))
                .await;
            let result = json!({ "num_turns": 0, "local_command": "compact" });
            harness
                .offer(without_reason(with(result_frame("compacted", ""), result)))
                .await;
        } else {
            harness
                .offer(without_reason(result_frame("done", "Done.")))
                .await;
        }
        assert_eq!(harness.items("compaction"), updates);
        assert_eq!(harness.terminals()[0]["status"], status, "{name}");
        assert_eq!(harness.items("assistant_message").is_empty(), compact);
        if status == "failed" {
            let failure = failure(&harness);
            assert_eq!(failure["class"], "usage_limit");
            assert_eq!(failure["message"], limit_error);
            assert_eq!(failure["resetAt"], iso_from_epoch_ms(resets_at * 1000));
        }
    }
}

// 10424 "keeps an unreported /compact failure's reason on the compaction, not as a reply"
#[tokio::test(start_paused = true)]
async fn a_refused_compact_keeps_its_reason_on_the_compaction() {
    let harness = start_with(Options::default(), "/compact").await;
    let reason = "Not enough messages to compact.";
    let output = format!("<local-command-stdout>{reason}</local-command-stdout>");
    let result = json!({ "num_turns": 0, "local_command": "compact" });
    harness
        .offer_all([
            system_frame("status", "compacting", json!({ "status": "compacting" })),
            with(
                assistant_frame("command-output", reason),
                json!({ "local_command_source": output }),
            ),
            without_reason(with(result_frame("refused", reason), result)),
        ])
        .await;
    let settled = harness.items("compaction").pop().unwrap();
    assert_eq!(settled["status"], "failed");
    assert_eq!(settled["summary"], reason);
    assert_eq!(harness.items("assistant_message"), Vec::<Value>::new());
    assert_eq!(harness.terminals().len(), 1);
}

// 10493 "classifies retried terminal API failures after $name" (4 cases)
#[tokio::test(start_paused = true)]
async fn a_limit_of_the_thread_itself_classifies_the_failure() {
    let cases: [(&[&str], bool); 4] = [
        (&["rate_limit"], true),
        (&["rate_limit", "nested-ok"], true),
        (&["nested-limit"], false),
        (&["rate_limit", "ok"], false),
    ];
    for (evidence, limited) in cases {
        let harness = started().await;
        for (index, evidence) in evidence.iter().enumerate() {
            let mut frame = assistant_frame(&format!("evidence-{index}"), "Response.");
            if evidence.contains("limit") {
                frame["error"] = json!("rate_limit");
                frame["api_error_params"] = json!({ "rate_limit_info": {
                    "status": "rejected",
                    "rateLimitType": "five_hour",
                    "resetsAt": 1_790_298_600,
                } });
            }
            if evidence.starts_with("nested") {
                frame["parent_tool_use_id"] = json!("nested-tool");
            }
            harness.offer(frame).await;
        }
        let failed = with(
            result_frame("failed", "API Error"),
            json!({ "is_error": true, "terminal_reason": "api_error" }),
        );
        harness.offer(failed).await;
        let failure = failure(&harness);
        let (class, message, reset) = if limited {
            (
                "usage_limit",
                "Claude usage limit reached. Send the message again once the limit resets.",
                Some(json!("2026-09-25T01:10:00.000Z")),
            )
        } else {
            (
                "provider_error",
                "Claude gave up after repeated API errors.",
                None,
            )
        };
        assert_eq!(failure["class"], class, "{evidence:?}");
        assert_eq!(failure.get("resetAt").cloned(), reset, "{evidence:?}");
        assert_eq!(failure["message"], message, "{evidence:?}");
    }
}

struct Gateway {
    status: u64,
    error: &'static str,
    /// What the SDK's own limit event says, if one comes.
    limit: Option<Value>,
    result: String,
    seconds: i64,
}

fn upstream(status: u64, cooldown: &str, seconds: i64, error_type: &str) -> Gateway {
    Gateway {
        status,
        error: "server_error",
        limit: None,
        result: format!(
            r#"API Error: {status} [claude/claude-opus-5-5] [429]: {{"type":"error","error":{{"type":"{error_type}","message":"Please try again later."}}}} (reset after {cooldown})."#
        ),
        seconds,
    }
}

fn proxied(limit: Option<Value>, result: &str, seconds: i64) -> Gateway {
    Gateway {
        status: 429,
        error: "rate_limit",
        limit,
        result: result.to_owned(),
        seconds,
    }
}

// 10577 "recovers wrapped gateway limits with status $status and cooldown $cooldown" (14 cases)
#[tokio::test(start_paused = true)]
async fn recovers_the_reset_of_a_wrapped_gateway_limit() {
    const COOLING: &str = "API Error: Request rejected (429) · All credentials for model claude-opus-5-5 are cooling down";
    let typed = "rate_limit_error";
    let wrapped = format!(
        "{COOLING} (reset after 1h2m3s) (last error: rate_limit_error: Please try again later.)"
    );
    let five_hours = |resets_in: Option<i64>| {
        let mut info = json!({ "status": "rejected", "rateLimitType": "five_hour" });
        if let Some(resets_in) = resets_in {
            info["resetsIn"] = json!(resets_in);
        }
        Some(info)
    };
    let cases = [
        upstream(503, "4m 6s", 246, typed),
        upstream(503, "1h 2m 3s", 3723, typed),
        upstream(503, "7s", 7, typed),
        upstream(503, "0s", 0, typed),
        upstream(503, "unknown", 0, typed),
        upstream(503, "999999999999999999999999h", 0, typed),
        upstream(503, "4m 6s", 0, "overloaded_error"),
        upstream(401, "4m 6s", 0, typed),
        proxied(five_hours(Some(60)), &wrapped, 3723),
        proxied(five_hours(Some(7200)), &wrapped, 7200),
        proxied(five_hours(None), &wrapped, 0),
        proxied(
            None,
            &format!("{COOLING} (last error: rate_limit_error (reset after 1h))"),
            0,
        ),
        proxied(
            None,
            &format!(
                "{COOLING} (reset after 1m) (last error: All credentials for model upstream are cooling down (reset after 1h))"
            ),
            60,
        ),
        proxied(
            Some(json!({ "status": "rejected", "isUsingOverage": false })),
            "API Error: Server is temporarily limiting requests (not your usage limit) · All credentials for model claude-opus-5-5 are cooling down (last error: rate_limit_error: This request would exceed your account's rate limit. Please try again later.) (reset after 2h26m17s)",
            8777,
        ),
    ];
    for case in cases {
        let harness = started().await;
        let now = harness.now();
        let mut frames = Vec::new();
        if let Some(mut info) = case.limit {
            let fields = info.as_object_mut().unwrap();
            if let Some(resets_in) = fields.remove("resetsIn") {
                let resets_at = now / 1000 + resets_in.as_i64().unwrap();
                fields.insert("resetsAt".to_owned(), json!(resets_at));
            }
            frames.push(limit_event(info));
        }
        frames.push(error_frame("limited", case.error, Value::Null));
        frames.push(failed_result(&case.result, case.status));
        harness.offer_all(frames).await;
        let failure = failure(&harness);
        let proxied = case.error == "rate_limit";
        let class = if case.seconds > 0 || proxied {
            "usage_limit"
        } else {
            "provider_error"
        };
        assert_eq!(failure["class"], class, "{}", case.result);
        let reset = failure.get("resetAt").cloned();
        if case.seconds > 0 {
            assert_eq!(failure["retryable"], true);
            let resets_at = iso_from_epoch_ms(now + case.seconds * 1000);
            assert_eq!(reset, Some(json!(resets_at)), "{}", case.result);
        } else {
            assert_eq!(reset, proxied.then_some(Value::Null), "{}", case.result);
        }
    }
}

// 10696 "keeps a gateway's reset on a direct 429 with cooldown '$cooldown'" (6 cases)
#[tokio::test(start_paused = true)]
async fn keeps_a_gateways_reset_on_a_direct_limit() {
    for (cooldown, seconds) in [
        (" (reset after 1h2m3s)", 3723),
        (" (reset after 4m 6s) (last error: rate limited)", 246),
        (
            " (last error: rate_limit_error: This request would exceed your account's rate limit. Please try again later.) (reset after 19h30m2s)",
            70_202,
        ),
        (
            " (last error: All credentials for model upstream are cooling down (reset after 1h)) (reset after 1m)",
            60,
        ),
        (
            " (last error: Request rejected (429) (reset after 1h) (last error: rate limited))",
            0,
        ),
        ("", 0),
    ] {
        let harness = started().await;
        let now = harness.now();
        // An API-key session reports a gateway's 429 only as text.
        let result = format!(
            "API Error: Request rejected (429) · All credentials for model claude-opus-5-5 are cooling down{cooldown}"
        );
        let mut limited = assistant_frame("limited", &result);
        limited["error"] = json!("rate_limit");
        harness
            .offer_all([limited, failed_result(&result, 429)])
            .await;
        let failure = failure(&harness);
        assert_eq!(failure["class"], "usage_limit");
        let reset = if seconds > 0 {
            json!(iso_from_epoch_ms(now + seconds * 1000))
        } else {
            Value::Null
        };
        assert_eq!(failure.get("resetAt"), Some(&reset), "{cooldown}");
    }
}

fn api_retry(changes: Value) -> Value {
    let fields = json!({
        "attempt": 1,
        "max_retries": 10,
        "retry_delay_ms": 600,
        "error_status": 503,
        "error": "server_error",
    });
    system_frame("api_retry", "api-retry", with(fields, changes))
}

fn retries(harness: &Harness) -> Vec<Value> {
    let mut errors = harness.items("error");
    errors.retain(|item| !item["retry"].is_null());
    errors
}

// 13565 "resolves API retries on resumed assistant activity"
#[tokio::test(start_paused = true)]
async fn a_retry_recovers_once_claude_answers() {
    let harness = started().await;
    harness
        .offer(api_retry(json!({
            "attempt": 2,
            "retry_delay_ms": 1_500,
            "error_status": 529,
            "error": "overloaded",
        })))
        .await;
    let running = retries(&harness).pop().unwrap();
    assert_eq!(running["status"], "running");
    assert_eq!(running["failure"]["code"], "api_error_529");
    let retry = json!({ "attempt": 2, "maxAttempts": 10, "retryDelayMs": 1_500 });
    assert_eq!(running["retry"], retry);
    // The stream starting again settles the retry before any assistant message completes.
    harness
        .offer(json!({
            "type": "stream_event",
            "event": { "type": "message_start", "message": { "id": "recovered" } },
            "parent_tool_use_id": null,
            "uuid": "stream-recovered",
            "session_id": NATIVE_SESSION,
        }))
        .await;
    assert_eq!(harness.terminals(), Vec::<Value>::new());
    let items = retries(&harness);
    assert_eq!(items.len(), 2);
    assert_eq!(items[1]["id"], running["id"]);
    assert_eq!(items[1]["status"], "completed");
    assert_eq!(items[1]["title"], "Provider recovered");
    harness
        .offer(assistant_frame("opening", "Opening GitHub."))
        .await;
    assert_eq!(harness.finish("opened").await, "completed");
    // A recovered retry must not fire its budget later.
    harness.advance(600).await;
    assert_eq!(harness.terminals().len(), 1);
}

// 13687 "fails a turn whose API retries outlast the retry budget: %s", the cases "closed",
// "interrupt-hangs", "close-hangs" and "synthetic"; a close that returns while the process runs on
// ("unconfirmed") cannot happen in this runner
#[tokio::test(start_paused = true)]
async fn retries_past_their_budget_fail_the_turn() {
    for response in ["closed", "interrupt-hangs", "close-hangs", "synthetic"] {
        let mut options = Options::default();
        if response == "interrupt-hangs" {
            let default = Arc::clone(&options.answer);
            options.answer = Arc::new(move |request| {
                if request["subtype"] == "interrupt" {
                    Reply::Never
                } else {
                    default(request)
                }
            });
        }
        if response == "close-hangs" {
            options.close_delay = Duration::from_secs(3600);
        }
        let harness = start_with(options, "Summarize the repo.").await;
        harness.offer(api_retry(json!({}))).await;
        assert_eq!(retries(&harness)[0]["status"], "running");
        if response == "synthetic" {
            // The CLI reports the API error as a frame of its own; that is not recovery.
            let message = json!({ "model": "<synthetic>", "stop_reason": "end_turn" });
            harness
                .offer(with(
                    assistant_frame("retry-notice", "API Error: 503"),
                    json!({ "message": message }),
                ))
                .await;
            assert!(!harness.items("assistant_message").is_empty());
        }
        harness.advance(540).await;
        assert_eq!(harness.terminals(), Vec::<Value>::new(), "{response}");
        harness.advance(60).await;
        assert_eq!(harness.requested("interrupt").len(), 1, "{response}");
        harness.advance(30).await;
        let terminals = harness.terminals();
        assert_eq!(terminals.len(), 1, "{response}");
        assert_eq!(terminals[0]["status"], "failed", "{response}");
        assert_eq!(terminals[0]["failure"]["code"], "api_error_503");
        assert_eq!(terminals[0]["retry"]["attempt"], 1);
        assert_eq!(lock(&harness.seen).closes, 1, "{response}");
    }
}

// 13781 "keeps a user Stop interrupted when the retry budget passes before it settles"
#[tokio::test(start_paused = true)]
async fn a_stop_stays_interrupted_past_the_retry_budget() {
    let options = Options {
        answer: Arc::new(|request| match request["subtype"].as_str() {
            Some("interrupt") => Reply::Never,
            _ => Reply::Success(json!({})),
        }),
        ..Options::default()
    };
    let harness = start_with(options, "Summarize the repo.").await;
    harness.offer(api_retry(json!({}))).await;
    harness.advance(595).await;
    harness.interrupt("card", false).await.unwrap();
    harness.advance(60).await;
    let terminals = harness.terminals();
    assert_eq!(terminals.len(), 1);
    assert_eq!(terminals[0]["status"], "interrupted");
}

// 13825 "fails a success-shaped Claude result with %s" (2 cases)
#[tokio::test(start_paused = true)]
async fn a_result_shaped_like_success_can_fail() {
    for (changes, code) in [
        (json!({ "terminal_reason": "api_error" }), "api_error"),
        (json!({ "api_error_status": 529 }), "api_error_529"),
    ] {
        let harness = started().await;
        let details = "Provider failure details.";
        harness
            .offer(with(result_frame("failed", details), changes))
            .await;
        let failure = failure(&harness);
        assert_ne!(failure["message"], "");
        assert_eq!(failure["class"], "provider_error");
        assert_eq!(failure["code"], code);
        assert!(!harness.assistant_texts().contains(&json!(details)));
    }
}

// 13881 "classifies blocking_limit by its rate-limit evidence ($windowStatus window)" (2 cases)
#[tokio::test(start_paused = true)]
async fn a_blocking_limit_follows_its_evidence() {
    for (window, class, expected) in [
        (
            "allowed",
            "provider_error",
            "Claude stopped: the prompt exceeds the model's context window.",
        ),
        (
            "rejected",
            "usage_limit",
            "Claude usage limit reached. Send the message again once the limit resets.",
        ),
    ] {
        let harness = started().await;
        let mut refused = assistant_frame("refused", "Prompt is too long");
        refused["error"] = json!("invalid_request");
        harness
            .offer_all([
                limit_event(json!({ "status": window, "rateLimitType": "five_hour" })),
                refused,
                with(
                    result_frame("failed", "Prompt is too long"),
                    json!({
                        "is_error": true,
                        "num_turns": 189,
                        "terminal_reason": "blocking_limit",
                    }),
                ),
            ])
            .await;
        let failure = failure(&harness);
        assert_eq!(failure["class"], class);
        assert_eq!(failure["code"], "blocking_limit");
        let message = failure["message"].as_str().unwrap();
        assert!(message.contains(expected), "{message}");
        if class == "provider_error" {
            assert!(message.contains("/compact"), "{message}");
        }
    }
}

// 17261 "does not keep a turn silently running when Claude goes quiet $case" (5 cases)
#[tokio::test(start_paused = true)]
async fn an_hour_of_silence_is_shown() {
    let status = system_frame("status", "requesting", json!({ "status": "requesting" }));
    let progress = system_frame(
        "task_progress",
        "progress",
        json!({
            "task_id": "earlier-background-task",
            "description": "Earlier background task",
            "usage": { "total_tokens": 1, "tool_uses": 0, "duration_ms": 1 },
        }),
    );
    let task = |id: &str, more: Value| {
        let fields = json!({ "task_id": id, "description": "A task" });
        system_frame("task_started", id, with(fields, more))
    };
    let cases = [
        ("prompt started", None, true),
        ("request sent", Some(status), true),
        (
            "forked skill",
            Some(task("forked-skill-task", json!({}))),
            false,
        ),
        (
            "nested task",
            Some(task("earlier-nested-task", json!({ "spawn_depth": 2 }))),
            true,
        ),
        ("background progress", Some(progress), true),
    ];
    for (name, last, shown) in cases {
        let harness = start_with(Options::default(), "start again").await;
        harness.settle().await;
        let prompt = harness.offered()[0]["uuid"].clone();
        for state in ["queued", "started"] {
            harness
                .offer(json!({
                    "type": "command_lifecycle",
                    "command_uuid": prompt,
                    "state": state,
                    "uuid": state,
                    "session_id": NATIVE_SESSION,
                }))
                .await;
        }
        if let Some(last) = last {
            harness.offer(last).await;
        }
        assert_eq!(harness.terminals(), Vec::<Value>::new());
        harness.advance(3600).await;
        let ended = !harness.terminals().is_empty();
        if shown {
            let noticed =
                !harness.items("system_notice").is_empty() || !harness.items("error").is_empty();
            assert!(ended || noticed, "{name}");
        } else {
            assert!(!ended, "{name}");
        }
    }
}

// 17380 "releases the silence watch once Claude answers each request". The runtime keeps one
// deadline instead of sleeping watches, so what shows is that none fires after the answers.
#[tokio::test(start_paused = true)]
async fn an_answered_request_is_no_longer_watched() {
    let harness = start_with(Options::default(), "start again").await;
    harness.settle().await;
    for index in 0..5 {
        harness
            .offer(system_frame(
                "status",
                "requesting",
                json!({ "status": "requesting" }),
            ))
            .await;
        harness.advance(500).await;
        harness
            .offer(json!({
                "type": "stream_event",
                "event": {
                    "type": "message_start",
                    "message": { "id": format!("msg_watch_{index}") },
                },
                "parent_tool_use_id": null,
                "uuid": format!("stream-{index}"),
                "session_id": NATIVE_SESSION,
            }))
            .await;
    }
    harness.advance(3600).await;
    assert_eq!(harness.terminals(), Vec::<Value>::new());
    assert_eq!(harness.items("error"), Vec::<Value>::new());
}
