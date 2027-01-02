use std::collections::VecDeque;
use std::path::PathBuf;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;
use crate::claude_session::{ClaudeControlChannel, ClaudeInbound, ClaudeToolPermissionRequest};

// ---------------------------------------------------------------------------------------------
// Replays: the TS adapter's event lists (rust/fixtures/claude_session_runtime) for the CLI
// transcripts already in the repo (apps/server/src/orchestration-v2/testkit/fixtures).
// ---------------------------------------------------------------------------------------------

struct TestHost {
    now_ms: i64,
    /// Drawn first by `random_uuid`, for tests that need distinct ids.
    uuids: VecDeque<String>,
}

impl ClaudeSessionHost for TestHost {
    fn now_ms(&mut self) -> i64 {
        self.now_ms
    }

    fn catalog_context_window(&self, _model_selection: &Value) -> Option<u64> {
        Some(200_000)
    }

    fn api_model_id(&self, model_selection: &Value) -> String {
        model_selection
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    }

    fn reported_model_slug(&self, reported: &str) -> String {
        reported.to_owned()
    }

    fn href(&self, url: &str) -> Option<String> {
        url.starts_with("https://").then(|| url.to_owned())
    }

    /// The TS replay harness seeds its random source per fixture, so its first runtime request
    /// id always ends in this UUID.
    fn random_uuid(&mut self) -> String {
        if let Some(uuid) = self.uuids.pop_front() {
            return uuid;
        }
        "4d5d9862-e86b-4ae5-89bd-fef707188ea9".to_owned()
    }

    /// The built-in catalog resolves the `haiku` alias the nested-subagent fixture asks for, and
    /// lists the dated API id Claude reports for Haiku 4.5.
    fn model_slug(&self, slug_or_alias: &str) -> String {
        match slug_or_alias {
            "haiku" => "claude-haiku-5-5".to_owned(),
            "claude-haiku-4-5-20251001" => "claude-haiku-4-5".to_owned(),
            other => other.to_owned(),
        }
    }

    /// The fixtures' models offer the catalog's usual efforts.
    fn offers_effort(&self, _model: &str, effort: &str) -> bool {
        matches!(effort, "low" | "medium" | "high" | "xhigh" | "max")
    }

    /// The replays write no subagent transcripts.
    fn subagent_transcript_effort(
        &mut self,
        _cwd: Option<&str>,
        _native_thread_id: &str,
        _task_id: &str,
        _completed: bool,
    ) -> Option<String> {
        None
    }

    fn read_task_list(
        &mut self,
        _cwd: Option<&str>,
        _native_thread_id: &str,
    ) -> Option<ClaudeTaskList> {
        None
    }
}

fn runtime() -> ClaudeSessionRuntime<TestHost> {
    ClaudeSessionRuntime::new(
        TestHost {
            now_ms: 2,
            uuids: VecDeque::new(),
        },
        "provider-session:test".to_owned(),
        None,
    )
}

/// The tool request a card answered and the permission result it writes back.
fn permission(answer: ClaudeRequestAnswer) -> (ClaudeToolPermissionRequest, Value) {
    let ClaudeRequestAnswer::ToolPermission { request, result } = answer else {
        panic!("a tool approval answers a tool request");
    };
    (*request, result)
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn read_ndjson(path: PathBuf) -> Vec<Value> {
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn is_iso_time(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 24
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[10] == b'T'
        && bytes[13] == b':'
        && bytes[16] == b':'
        && bytes[19] == b'.'
        && bytes[23] == b'Z'
        && bytes.iter().enumerate().all(|(index, byte)| {
            [4, 7, 10, 13, 16, 19, 23].contains(&index) || byte.is_ascii_digit()
        })
}

/// Timestamps come from each runtime's clock; the issue compares events without them.
fn without_times(value: &Value) -> Value {
    match value {
        Value::String(text) if is_iso_time(text) => json!("<time>"),
        Value::Array(items) => Value::Array(items.iter().map(without_times).collect()),
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, value)| (key.clone(), without_times(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Drives the runtime the way the replay query runner drives the TS adapter: `query.open` starts
/// a process, `prompt.offer` starts the next recorded turn on it, `query.interrupt` interrupts it (and closes the query),
/// inbound frames are SDK messages, `runtime_exit` ends the query.
fn replay(name: &str) -> (Vec<Value>, Vec<Value>) {
    let golden = read_ndjson(repo_root().join(format!(
        "rust/fixtures/claude_session_runtime/{name}.ndjson"
    )));
    let transcript = read_ndjson(repo_root().join(format!(
        "rust/fixtures/claude_session_runtime/transcripts/{name}.ndjson"
    )));
    let mut starts: VecDeque<Value> = VecDeque::new();
    let mut interrupts: VecDeque<Value> = VecDeque::new();
    let mut steers: VecDeque<Value> = VecDeque::new();
    let mut responses: VecDeque<Value> = VecDeque::new();
    let mut expected = Vec::new();
    let mut provider_session = None;
    for line in &golden {
        match line.get("call").and_then(Value::as_str) {
            Some("openSession") => provider_session = Some(line["input"].clone()),
            // compactThread is startTurn with the `/compact` prompt.
            Some("startTurn" | "compactThread") => starts.push_back(line["input"].clone()),
            Some("interruptTurn") => interrupts.push_back(line["input"].clone()),
            Some("steerTurn") => steers.push_back(line["input"].clone()),
            Some("respondToRuntimeRequest") => responses.push_back(line["input"].clone()),
            Some(other) => panic!("{name}: unexpected call {other}"),
            None => expected.push(without_times(&line["event"])),
        }
    }

    let session_id = starts[0]["providerThread"]["providerSessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut runtime = ClaudeSessionRuntime::new(
        TestHost {
            now_ms: 2,
            uuids: VecDeque::new(),
        },
        session_id,
        None,
    );
    runtime.set_provider_session(provider_session.expect("a recorded openSession"));
    let mut closed = false;
    let mut permission_mode: Option<String> = None;
    let mut channel = ClaudeControlChannel::new();
    let mut expected_answers: VecDeque<Value> = VecDeque::new();
    let mut continuations = 0_usize;
    for entry in &transcript {
        let label = entry
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match entry.get("type").and_then(Value::as_str) {
            // A new process: the next prompt opens its query.
            Some("expect_outbound") if label.starts_with("query.open") => {
                closed = false;
                permission_mode = entry["frame"]["options"]["permissionMode"]
                    .as_str()
                    .map(str::to_owned);
            }
            Some("expect_outbound") if label.starts_with("permission.response") => {
                let answered = expected_answers.pop_front().expect("an answered request");
                assert_eq!(answered, entry["frame"]["result"], "{name}: {label}");
            }
            // A prompt offered into the running turn is a steer.
            Some("expect_outbound")
                if label.starts_with("prompt.offer")
                    && entry["frame"]["message"]["priority"] == "next" =>
            {
                let input = steers.pop_front().expect("a recorded steerTurn");
                let prompt =
                    ClaudePromptReservation::plain_text(input["message"]["text"].as_str().unwrap());
                let steer_uuid = entry["frame"]["message"]["uuid"]
                    .as_str()
                    .unwrap_or("steer-uuid")
                    .to_owned();
                runtime
                    .steer_turn(ClaudeSteerStart {
                        input,
                        steer_uuid,
                        prompt,
                    })
                    .unwrap();
            }
            Some("expect_outbound") if label.starts_with("prompt.offer") => {
                let input = starts.pop_front().expect("a recorded startTurn");
                let native = input["providerThread"]["nativeThreadRef"]["nativeId"]
                    .as_str()
                    .unwrap()
                    .to_owned();
                if closed || runtime.active_provider_turn_id().is_some() {
                    panic!("{name}: no live query for the next turn");
                }
                if runtime.query.is_none() {
                    runtime.open_query(&native, permission_mode.as_deref());
                }
                let query_policy = replay_query_policy(&input);
                if let Some(mode) = &permission_mode {
                    assert_eq!(&query_policy.permission_mode, mode, "{name}: query policy");
                }
                let title = input["appThread"]["title"].as_str().unwrap_or_default();
                let renamed = runtime
                    .session_title_needs_rename(&native, title)
                    .then_some(true);
                let prompt =
                    ClaudePromptReservation::plain_text(input["message"]["text"].as_str().unwrap());
                // The replay runner rewrites recorded echoes to the offered uuid; offering the
                // recorded one is the same.
                let prompt_uuid = entry["frame"]["message"]["uuid"]
                    .as_str()
                    .map(str::to_owned);
                runtime
                    .start_turn(ClaudeTurnStart {
                        input,
                        prompt,
                        session_title_renamed: renamed,
                        query_policy,
                        prompt_uuid,
                    })
                    .unwrap();
            }
            Some("expect_outbound") if label.starts_with("query.interrupt") => {
                let input = interrupts.pop_front().expect("a recorded interruptTurn");
                runtime.interrupt_turn(&input).unwrap();
                // interruptTurn closes the query; its stream then ends.
                runtime.query_exited(ClaudeQueryExit::default());
                closed = true;
            }
            Some("emit_inbound") if !closed && entry["frame"]["type"] == "permission.request" => {
                let request = replayed_permission_request(&mut channel, &entry["frame"]);
                let result = match runtime.handle_tool_permission(&request).unwrap() {
                    ClaudeToolPermissionOutcome::Answer(result) => result,
                    ClaudeToolPermissionOutcome::Pending { runtime_request_id } => {
                        let response = responses.pop_front().expect("a recorded response");
                        assert_eq!(response["requestId"], json!(runtime_request_id));
                        let (asked, result) =
                            permission(runtime.respond_to_runtime_request(&response).unwrap());
                        assert_eq!(asked, request);
                        result
                    }
                    ClaudeToolPermissionOutcome::AwaitingTurn => {
                        panic!("{name}: a permission request without an active turn")
                    }
                };
                // What the CLI reads back: the control response's `response`.
                let line = channel.permission_response(&request, result).unwrap();
                let written: Value = serde_json::from_str(&line).unwrap();
                expected_answers.push_back(written["response"]["response"].clone());
            }
            Some("emit_inbound") if !closed => {
                runtime.handle_message(&entry["frame"]);
                start_continuations(&mut runtime, &mut starts, &mut continuations);
            }
            Some("runtime_exit") if !closed => runtime.query_exited(ClaudeQueryExit::default()),
            _ => {}
        }
    }
    assert!(starts.is_empty(), "{name}: unused startTurn inputs");
    assert_eq!(continuations, 0, "{name}: unstarted continuation requests");
    assert!(interrupts.is_empty(), "{name}: unused interruptTurn inputs");
    assert!(steers.is_empty(), "{name}: unused steerTurn inputs");
    assert!(
        responses.is_empty(),
        "{name}: unused respondToRuntimeRequest inputs"
    );
    assert!(
        expected_answers.is_empty(),
        "{name}: unchecked permission answers"
    );
    let actual = runtime
        .take_events()
        .iter()
        .map(|event| without_times(&serde_json::to_value(event).unwrap()))
        .collect();
    (actual, expected)
}

/// Orchestration starts a requested continuation once the thread is idle: the next recorded
/// startTurn, which a provider-created message marks as the continuation.
fn start_continuations(
    runtime: &mut ClaudeSessionRuntime<TestHost>,
    starts: &mut VecDeque<Value>,
    continuations: &mut usize,
) {
    *continuations += runtime.take_continuation_requests().len();
    while *continuations > 0
        && runtime.active_provider_turn_id().is_none()
        && starts
            .front()
            .is_some_and(|input| input["message"]["creationSource"] == "provider")
    {
        *continuations -= 1;
        let input = starts.pop_front().unwrap();
        let query_policy = replay_query_policy(&input);
        runtime
            .start_turn(ClaudeTurnStart {
                input,
                prompt: ClaudePromptReservation::plain_text(""),
                session_title_renamed: None,
                query_policy,
                prompt_uuid: None,
            })
            .unwrap();
        *continuations += runtime.take_continuation_requests().len();
    }
}

/// The turn's query policy (`queryPolicyForTurn`; the replays run with bypass available). The
/// replay checks its permission mode against the transcript's `query.open`.
fn replay_query_policy(input: &Value) -> ClaudeTurnQueryPolicy {
    let policy = crate::claude_query_options::claude_runtime_query_policy_for_runtime_policy(
        &input["runtimePolicy"],
        crate::claude_query_options::ClaudeBypassAvailability::default(),
    )
    .expect("a replayed runtime policy");
    ClaudeTurnQueryPolicy::from(&policy)
}

/// The transcript's `permission.request` (the SDK's `canUseTool` arguments) as the CLI's
/// `can_use_tool` control request, read through the control channel.
fn replayed_permission_request(
    channel: &mut ClaudeControlChannel,
    frame: &Value,
) -> ClaudeToolPermissionRequest {
    let options = &frame["options"];
    let mut request = json!({
        "subtype": "can_use_tool",
        "tool_name": frame["toolName"],
        "input": frame["input"],
        "tool_use_id": options["toolUseID"],
    });
    for (from, to) in [
        ("suggestions", "permission_suggestions"),
        ("blockedPath", "blocked_path"),
        ("decisionReason", "decision_reason"),
        ("title", "title"),
        ("displayName", "display_name"),
        ("description", "description"),
        ("agentID", "agent_id"),
    ] {
        if let Some(value) = options.get(from) {
            request[to] = value.clone();
        }
    }
    let line = json!({ "type": "control_request", "request_id": "perm-1", "request": request });
    match channel.handle_line(&line.to_string()).unwrap().inbound {
        Some(ClaudeInbound::ToolPermission(request)) => *request,
        other => panic!("not a permission request: {other:?}"),
    }
}

fn assert_replay(name: &str) {
    let (actual, expected) = replay(name);
    let types = |events: &[Value]| -> Vec<String> {
        events
            .iter()
            .map(|event| event["type"].as_str().unwrap_or_default().to_owned())
            .collect()
    };
    assert_eq!(types(&actual), types(&expected), "{name}: event types");
    for (index, (actual, expected)) in actual.iter().zip(&expected).enumerate() {
        assert_eq!(actual, expected, "{name}: event {index}");
    }
}

#[test]
fn replays_simple() {
    assert_replay("simple");
}

#[test]
fn replays_multi_turn() {
    assert_replay("multi_turn");
}

#[test]
fn replays_result_is_error_then_recovery() {
    assert_replay("claude_result_is_error");
}

#[test]
fn replays_read_only_tool_calls() {
    assert_replay("tool_call_read_only");
}

#[test]
fn replays_interrupt_before_output() {
    assert_replay("turn_interrupt");
}

#[test]
fn replays_interrupt_during_a_running_tool() {
    assert_replay("turn_interrupt_mid_tool");
}

#[test]
fn replays_a_turn_after_an_interrupted_process() {
    assert_replay("turn_interrupt_restart");
}

#[test]
fn replays_a_queued_turn() {
    assert_replay("queued_turn");
}

#[test]
fn replays_a_command_tool_call() {
    assert_replay("tool_call_workspace_never");
}

#[test]
fn replays_web_fetch_and_web_search() {
    assert_replay("web_search");
}

#[test]
fn replays_a_turn_on_a_resumed_idle_session() {
    assert_replay("claude_idle_resume");
}

#[test]
fn replays_a_turn_after_a_restart() {
    assert_replay("multi_turn_restart");
}

#[test]
fn replays_an_approved_command_on_request() {
    assert_replay("tool_call_read_only_on_request");
}

#[test]
fn replays_an_approved_command_with_granular_approvals() {
    assert_replay("tool_call_restricted_granular");
}

#[test]
fn replays_a_declined_write_with_streamed_output() {
    assert_replay("tool_call_denied_write");
}

#[test]
fn replays_streamed_text_around_a_command() {
    assert_replay("command_output_streaming");
}

#[test]
fn replays_streamed_mcp_tool_calls() {
    assert_replay("claude_mcp_tool_presentation");
}

#[test]
fn replays_two_foreground_subagents() {
    assert_replay("subagent");
}

#[test]
fn replays_a_nested_subagent_with_its_model() {
    assert_replay("claude_nested_subagent_model");
}

#[test]
fn replays_a_compaction_after_a_peer_turn_and_its_continuation() {
    assert_replay("claude_compact_after_peer_turn");
}

#[test]
fn replays_a_compaction_that_settles_with_a_peer_turn_without_echoes() {
    assert_replay("claude_compact_after_peer_turn_no_echo");
}

// ---------------------------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------------------------

fn turn_input(ordinal: u64) -> Value {
    json!({
        "appThread": { "title": "Title" },
        "threadId": "thread:1",
        "runId": format!("run:{ordinal}"),
        "runOrdinal": ordinal,
        "providerTurnOrdinal": ordinal,
        "attemptId": format!("attempt:{ordinal}"),
        "rootNodeId": format!("node:root:{ordinal}"),
        "providerThread": {
            "id": "provider-thread:1",
            "nativeThreadRef": { "driver": "claudeAgent", "nativeId": "native-1", "strength": "strong" },
            "nativeConversationHeadRef": null,
            "status": "active",
            "firstRunOrdinal": 1,
            "nativeMetadata": { "title": "Title" }
        },
        "message": { "text": "hi", "attachments": [], "createdBy": "user", "creationSource": "web" },
        "modelSelection": { "instanceId": "claudeAgent", "model": "claude-sonnet-4-6" },
        "runtimePolicy": { "cwd": null }
    })
}

fn started(ordinal: u64) -> ClaudeSessionRuntime<TestHost> {
    let mut runtime = runtime();
    runtime.open_query("native-1", Some("default"));
    runtime
        .start_turn(ClaudeTurnStart {
            input: turn_input(ordinal),
            prompt: ClaudePromptReservation::plain_text("hi"),
            session_title_renamed: None,
            query_policy: ClaudeTurnQueryPolicy::default(),
            prompt_uuid: None,
        })
        .unwrap();
    runtime
}

fn event_values(runtime: &mut ClaudeSessionRuntime<TestHost>) -> Vec<Value> {
    runtime
        .take_events()
        .iter()
        .map(|event| serde_json::to_value(event).unwrap())
        .collect()
}

#[test]
fn a_cli_crash_mid_turn_fails_the_turn_with_the_exit_status() {
    let mut runtime = started(1);
    runtime.take_events();
    runtime.query_exited(ClaudeQueryExit {
        cause: Some(json!({ "message": "Claude Code process exited with code 1. stderr: boom" })),
        process_exit: Some((
            "Claude Code process exited with code 1.".to_owned(),
            "process_exited_nonzero".to_owned(),
        )),
    });
    let events = event_values(&mut runtime);
    let terminal = events.last().unwrap();
    assert_eq!(terminal["type"], "turn.terminal");
    assert_eq!(terminal["status"], "failed");
    assert_eq!(terminal["failureItemOrdinal"], 101);
    assert_eq!(
        terminal["failure"],
        json!({
            "class": "transport_error",
            "message": "Claude Code process exited with code 1.",
            "code": "process_exited_nonzero",
            "retryable": null
        })
    );
    assert_eq!(events[1]["providerThread"]["status"], "idle");
    assert_eq!(runtime.active_provider_turn_id(), None);
}

#[test]
fn an_interrupted_query_settles_the_running_tool_and_turn_as_interrupted() {
    let mut runtime = started(1);
    runtime.handle_message(&json!({
        "type": "assistant",
        "uuid": "u-1",
        "parent_tool_use_id": null,
        "message": {
            "id": "msg-1",
            "model": "claude-sonnet-4-6",
            "content": [{ "type": "tool_use", "id": "toolu_1", "name": "Bash", "input": { "command": "sleep 30" } }]
        }
    }));
    runtime.take_events();
    let provider_turn_id = runtime.active_provider_turn_id().unwrap().to_owned();
    runtime
        .interrupt_turn(&json!({
            "providerThread": { "id": "provider-thread:1" },
            "providerTurnId": provider_turn_id
        }))
        .unwrap();
    runtime.query_exited(ClaudeQueryExit::default());
    let events = event_values(&mut runtime);
    let statuses: Vec<(String, String)> = events
        .iter()
        .map(|event| {
            let payload = event
                .get("node")
                .or_else(|| event.get("turnItem"))
                .or_else(|| event.get("providerTurn"))
                .or_else(|| event.get("providerThread"))
                .unwrap_or(event);
            (
                event["type"].as_str().unwrap().to_owned(),
                payload["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        statuses,
        [
            ("node.updated", "interrupted"),
            ("turn_item.updated", "interrupted"),
            ("provider_turn.updated", "interrupted"),
            ("provider_thread.updated", "idle"),
            ("turn.terminal", "interrupted"),
        ]
        .map(|(kind, status)| (kind.to_owned(), status.to_owned()))
    );
    // The native message cursor is the turn's weak ref once the turn wrote to the transcript.
    assert_eq!(
        events[2]["providerTurn"]["nativeTurnRef"]["nativeId"],
        "u-1"
    );
}

#[test]
fn interrupting_another_turn_is_refused() {
    let mut runtime = started(1);
    let error = runtime
        .interrupt_turn(
            &json!({ "providerThread": { "id": "provider-thread:1" }, "providerTurnId": "other" }),
        )
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Claude provider turn other is not the active turn."
    );
}

#[test]
fn a_second_turn_while_one_runs_is_refused() {
    let mut runtime = started(1);
    let error = runtime
        .start_turn(ClaudeTurnStart {
            input: turn_input(2),
            prompt: ClaudePromptReservation::default(),
            session_title_renamed: None,
            query_policy: ClaudeTurnQueryPolicy::default(),
            prompt_uuid: None,
        })
        .unwrap_err();
    assert!(matches!(
        error,
        ClaudeSessionRuntimeError::Protocol {
            reason: Some("previous_turn_active"),
            ..
        }
    ));
}

#[test]
fn a_turn_without_a_live_query_is_refused() {
    let mut runtime = runtime();
    let error = runtime
        .start_turn(ClaudeTurnStart {
            input: turn_input(1),
            prompt: ClaudePromptReservation::default(),
            session_title_renamed: None,
            query_policy: ClaudeTurnQueryPolicy::default(),
            prompt_uuid: None,
        })
        .unwrap_err();
    assert_eq!(error.to_string(), CLAUDE_QUERY_ENDED_BEFORE_TURN_DETAIL);
    assert!(runtime.take_events().is_empty());
}

#[test]
fn a_failed_rename_drops_the_applied_title() {
    let mut runtime = runtime();
    runtime.open_query("native-1", Some("default"));
    let mut input = turn_input(1);
    input["appThread"]["title"] = json!("Renamed");
    assert!(runtime.session_title_needs_rename("native-1", "Renamed"));
    runtime
        .start_turn(ClaudeTurnStart {
            input,
            prompt: ClaudePromptReservation::plain_text("hi"),
            session_title_renamed: Some(false),
            query_policy: ClaudeTurnQueryPolicy::default(),
            prompt_uuid: None,
        })
        .unwrap();
    let events = event_values(&mut runtime);
    assert_eq!(
        events[1]["providerThread"]["nativeMetadata"],
        json!({ "title": null, "claudeAttachmentBudget": { "bytesUsed": 4, "pagesUsed": 0 } })
    );
}

#[test]
fn a_prompt_suggestion_after_a_completed_turn_is_offered() {
    let mut runtime = started(1);
    runtime.handle_message(&json!({
        "type": "result", "subtype": "success", "is_error": false, "result": "done",
        "num_turns": 1, "uuid": "r-1", "session_id": "native-1", "usage": {}, "modelUsage": {}
    }));
    runtime.take_events();
    runtime.handle_message(&json!({ "type": "prompt_suggestion", "suggestion": "  Next?  " }));
    assert_eq!(
        event_values(&mut runtime),
        [json!({
            "type": "prompt_suggestion.updated",
            "driver": "claudeAgent",
            "threadId": "thread:1",
            "runId": "run:1",
            "text": "Next?"
        })]
    );
}

#[test]
fn the_signed_out_message_names_the_config_dir_when_set() {
    assert_eq!(
        claude_signed_out_message(Some("C:\\claude"), "/work"),
        "Claude could not authenticate. For subscription login, run `claude auth login` on this environment's machine from \"/work\", with CLAUDE_CONFIG_DIR set to \"C:\\\\claude\", then start a new thread. For API-key authentication, check this instance's configured credentials."
    );
}

#[test]
fn plain_text_prompts_reserve_their_json_bytes() {
    assert_eq!(ClaudePromptReservation::plain_text("ok").bytes, 4);
    assert_eq!(ClaudePromptReservation::plain_text("a\"é").bytes, 7);
}

#[test]
fn image_preview_paths_match_by_extension() {
    assert!(is_workspace_image_preview_path("/x/Shot.PNG"));
    assert!(!is_workspace_image_preview_path("/x/notes.md"));
}

// ---------------------------------------------------------------------------------------------
// canUseTool approvals and AskUserQuestion
// ---------------------------------------------------------------------------------------------

fn started_with_approvals() -> ClaudeSessionRuntime<TestHost> {
    let mut runtime = runtime();
    runtime.open_query("native-1", Some("default"));
    let mut input = turn_input(1);
    input["providerThread"]["providerSessionId"] = json!("provider-session:1");
    runtime
        .start_turn(ClaudeTurnStart {
            input,
            prompt: ClaudePromptReservation::plain_text("hi"),
            session_title_renamed: None,
            query_policy: ClaudeTurnQueryPolicy {
                permission_mode: "default".to_owned(),
                install_permission_callback: true,
            },
            prompt_uuid: None,
        })
        .unwrap();
    runtime.take_events();
    runtime
}

fn cli_permission_request(
    channel: &mut ClaudeControlChannel,
    request: Value,
) -> ClaudeToolPermissionRequest {
    let line = json!({ "type": "control_request", "request_id": "perm-1", "request": request });
    match channel.handle_line(&line.to_string()).unwrap().inbound {
        Some(ClaudeInbound::ToolPermission(request)) => *request,
        other => panic!("not a permission request: {other:?}"),
    }
}

/// Test 2: a `can_use_tool` control request becomes a request event with the P58
/// presentation; answering `acceptForSession` writes the P58 permission result back and the
/// turn completes.
#[test]
fn an_approval_round_trip_answers_the_cli_and_the_turn_completes() {
    let mut runtime = started_with_approvals();
    let mut channel = ClaudeControlChannel::new();
    runtime.handle_message(&json!({ "type": "assistant", "parent_tool_use_id": null, "message": {
        "id": "msg_1", "role": "assistant", "model": "claude-sonnet-4-6",
        "content": [{ "type": "tool_use", "id": "toolu_1", "name": "Bash", "input": { "command": "rm -rf build" } }]
    } }));
    runtime.take_events();
    let request = cli_permission_request(
        &mut channel,
        json!({
            "subtype": "can_use_tool",
            "tool_name": "Bash",
            "input": { "command": "rm -rf build" },
            "tool_use_id": "toolu_1",
            "decision_reason": "  Needs approval  ",
            "permission_suggestions": [
                { "type": "addRules", "rules": [{ "toolName": "Bash", "ruleContent": "rm -rf build" }], "behavior": "allow", "destination": "localSettings" }
            ]
        }),
    );
    let ClaudeToolPermissionOutcome::Pending { runtime_request_id } =
        runtime.handle_tool_permission(&request).unwrap()
    else {
        panic!("the request should wait for a decision");
    };
    let request_id = "runtime-request:provider:claudeAgent:provider-turn:provider-turn%3Aprovider%3AclaudeAgent%3Anative-turn%3Aturn%253Aattempt%253A1:native-request:toolu_1:4d5d9862-e86b-4ae5-89bd-fef707188ea9";
    assert_eq!(runtime_request_id, request_id);
    let events = event_values(&mut runtime);
    let types: Vec<_> = events.iter().map(|event| event["type"].clone()).collect();
    assert_eq!(
        types,
        [
            json!("node.updated"),
            json!("turn_item.updated"),
            json!("runtime_request.updated")
        ]
    );
    assert_eq!(events[0]["node"]["kind"], "approval_request");
    assert_eq!(
        events[0]["node"]["parentNodeId"],
        "node:provider:claudeAgent:native-item:toolu_1"
    );
    assert_eq!(
        events[2]["runtimeRequest"]["responseCapability"],
        json!({ "type": "live", "providerSessionId": "provider-session:1", "supportsFeedback": true })
    );
    let item = &events[1]["turnItem"];
    assert_eq!(item["type"], "approval_request");
    assert_eq!(item["requestKind"], "command");
    assert_eq!(item["prompt"], "rm -rf build");
    assert_eq!(item["reason"], "Needs approval");
    assert_eq!(item["ordinal"], 102);
    assert_eq!(runtime.pending_runtime_request_ids(), [request_id]);

    let (asked, result) = permission(
        runtime
            .respond_to_runtime_request(
                &json!({ "requestId": request_id, "decision": "acceptForSession" }),
            )
            .unwrap(),
    );
    assert!(runtime.pending_runtime_request_ids().is_empty());
    let line = channel.permission_response(&asked, result).unwrap();
    let written: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        written,
        json!({ "type": "control_response", "response": {
            "subtype": "success",
            "request_id": "perm-1",
            "response": {
                "behavior": "allow",
                "updatedInput": { "command": "rm -rf build" },
                "toolUseID": "toolu_1",
                "decisionClassification": "user_permanent",
                "updatedPermissions": [
                    { "type": "addRules", "rules": [{ "toolName": "Bash", "ruleContent": "rm -rf build" }], "behavior": "allow", "destination": "session" }
                ]
            }
        } })
    );

    runtime.handle_message(&json!({ "type": "user", "parent_tool_use_id": null, "message": { "role": "user", "content": [
        { "type": "tool_result", "tool_use_id": "toolu_1", "content": "" }
    ] } }));
    runtime.handle_message(&json!({
        "type": "result", "subtype": "success", "is_error": false, "result": "Done",
        "num_turns": 2, "uuid": "r-1", "session_id": "native-1", "usage": {}, "modelUsage": {}
    }));
    let events = event_values(&mut runtime);
    let terminal = events.last().unwrap();
    assert_eq!(terminal["type"], "turn.terminal");
    assert_eq!(terminal["status"], "completed");
    assert_eq!(runtime.active_provider_turn_id(), None);
}

#[test]
fn ask_user_question_waits_for_answers() {
    let mut runtime = started_with_approvals();
    let mut channel = ClaudeControlChannel::new();
    let questions = json!([{
        "question": "Which color?", "header": "Color", "multiSelect": false,
        "options": [{ "label": "Red", "description": "warm" }, { "label": "Blue", "description": "cool" }]
    }]);
    let request = cli_permission_request(
        &mut channel,
        json!({
            "subtype": "can_use_tool",
            "tool_name": "AskUserQuestion",
            "input": { "questions": questions },
            "tool_use_id": "toolu_q"
        }),
    );
    let ClaudeToolPermissionOutcome::Pending { runtime_request_id } =
        runtime.handle_tool_permission(&request).unwrap()
    else {
        panic!("AskUserQuestion waits for answers");
    };
    let events = event_values(&mut runtime);
    // The tool call starts, then the user-input request.
    let kinds: Vec<_> = events
        .iter()
        .map(|event| {
            format!(
                "{} {}",
                event["type"].as_str().unwrap(),
                event["node"]["kind"]
                    .as_str()
                    .or(event["turnItem"]["type"].as_str())
                    .or(event["runtimeRequest"]["kind"].as_str())
                    .unwrap_or_default()
            )
        })
        .collect();
    assert_eq!(
        kinds,
        [
            "node.updated tool_call",
            "turn_item.updated dynamic_tool",
            "node.updated user_input_request",
            "turn_item.updated user_input_request",
            "runtime_request.updated user_input",
        ]
    );
    assert_eq!(
        events[4]["runtimeRequest"]["responseCapability"],
        json!({ "type": "live", "providerSessionId": "provider-session:1" })
    );
    assert_eq!(
        events[3]["turnItem"]["questions"],
        json!([{
            "id": "Which color?", "header": "Color", "question": "Which color?",
            "options": [{ "label": "Red", "description": "warm" }, { "label": "Blue", "description": "cool" }],
            "multiSelect": false
        }])
    );
    // Decisions are for approvals; a user-input request takes answers.
    let (_, result) = permission(
        runtime
            .respond_to_runtime_request(
                &json!({ "requestId": runtime_request_id, "answers": { "Which color?": "Blue" } }),
            )
            .unwrap(),
    );
    assert_eq!(
        result,
        json!({
            "behavior": "allow",
            "updatedInput": { "questions": questions, "answers": { "Which color?": "Blue" } },
            "toolUseID": "toolu_q"
        })
    );
    assert!(runtime.take_events().is_empty());
}

#[test]
fn a_withdrawn_request_closes_its_card() {
    let mut runtime = started_with_approvals();
    let mut channel = ClaudeControlChannel::new();
    let request = cli_permission_request(
        &mut channel,
        json!({
            "subtype": "can_use_tool", "tool_name": "Write",
            "input": { "file_path": "/w/a.txt", "content": "x" }, "tool_use_id": "toolu_w"
        }),
    );
    let ClaudeToolPermissionOutcome::Pending { runtime_request_id } =
        runtime.handle_tool_permission(&request).unwrap()
    else {
        panic!("Write needs approval");
    };
    runtime.take_events();
    assert_eq!(runtime.withdraw_request("other"), None);
    let (_, answer) = permission(runtime.withdraw_request("perm-1").unwrap());
    assert_eq!(answer["behavior"], "deny");
    assert_eq!(answer["interrupt"], true);
    let events = event_values(&mut runtime);
    assert_eq!(events.len(), 3);
    assert_eq!(events[0]["runtimeRequest"]["status"], "cancelled");
    assert_eq!(events[0]["runtimeRequest"]["kind"], "file-change");
    assert_eq!(events[1]["node"]["status"], "cancelled");
    assert_eq!(events[2]["turnItem"]["status"], "cancelled");
    let error = runtime
        .respond_to_runtime_request(
            &json!({ "requestId": runtime_request_id, "decision": "accept" }),
        )
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("No pending Claude runtime request {runtime_request_id}.")
    );
}

#[test]
fn approval_answers_need_a_decision() {
    let mut runtime = started_with_approvals();
    let mut channel = ClaudeControlChannel::new();
    let request = cli_permission_request(
        &mut channel,
        json!({ "subtype": "can_use_tool", "tool_name": "Bash", "input": { "command": "ls" }, "tool_use_id": "toolu_b" }),
    );
    let ClaudeToolPermissionOutcome::Pending { runtime_request_id } =
        runtime.handle_tool_permission(&request).unwrap()
    else {
        panic!("Bash needs approval");
    };
    let error = runtime
        .respond_to_runtime_request(&json!({ "requestId": runtime_request_id }))
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("Claude command request {runtime_request_id} requires an approval decision.")
    );
    let (_, result) = permission(
        runtime
            .respond_to_runtime_request(&json!({ "requestId": runtime_request_id, "decision": "decline", "feedback": " use dir " }))
            .unwrap(),
    );
    assert_eq!(
        result,
        json!({
            "behavior": "deny",
            "message": "The user declined this tool call and said:\nuse dir",
            "toolUseID": "toolu_b",
            "decisionClassification": "user_reject"
        })
    );
}

#[test]
fn tool_requests_are_allowed_without_the_callback_and_denied_without_a_turn() {
    let mut channel = ClaudeControlChannel::new();
    let request = cli_permission_request(
        &mut channel,
        json!({ "subtype": "can_use_tool", "tool_name": "Bash", "input": { "command": "ls" }, "tool_use_id": "toolu_b" }),
    );
    let mut idle = runtime();
    assert_eq!(
        idle.handle_tool_permission(&request).unwrap(),
        ClaudeToolPermissionOutcome::Answer(json!({
            "behavior": "deny",
            "message": "Claude V2 adapter has no active turn for this tool request.",
            "toolUseID": "toolu_b"
        }))
    );
    let mut runtime = started(1);
    runtime.take_events();
    assert_eq!(
        runtime.handle_tool_permission(&request).unwrap(),
        ClaudeToolPermissionOutcome::Answer(json!({
            "behavior": "allow", "updatedInput": { "command": "ls" }, "toolUseID": "toolu_b"
        }))
    );
    // The tool call still starts.
    assert_eq!(event_values(&mut runtime)[0]["node"]["kind"], "tool_call");
}

#[test]
fn a_permission_request_without_a_turn_waits_for_a_continuation_and_shows_its_card() {
    let mut runtime = started_with_approvals();
    runtime.handle_message(&result_frame("r-1", &[], 1));
    assert_eq!(runtime.active_provider_turn_id(), None);
    runtime.take_events();
    let mut channel = ClaudeControlChannel::new();
    let request = cli_permission_request(
        &mut channel,
        json!({
            "subtype": "can_use_tool", "tool_name": "Bash",
            "input": { "command": "ls" }, "tool_use_id": "toolu_b"
        }),
    );
    assert_eq!(
        runtime.handle_tool_permission(&request).unwrap(),
        ClaudeToolPermissionOutcome::AwaitingTurn
    );
    assert!(
        runtime.take_events().is_empty(),
        "no card is shown before the continuation turn"
    );
    assert!(runtime.pending_runtime_request_ids().is_empty());
    let requests = runtime.take_continuation_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].thread_id, "thread:1");
    assert_eq!(requests[0].provider_thread_id, "provider-thread:1");
    assert_eq!(requests[0].native_thread_id, "native-1");

    let mut input = turn_input(2);
    input["providerThread"]["providerSessionId"] = json!("provider-session:1");
    input["message"] = json!({
        "text": "Background task completed.", "attachments": [],
        "createdBy": "agent", "creationSource": "provider"
    });
    runtime
        .start_turn(ClaudeTurnStart {
            input,
            prompt: ClaudePromptReservation::plain_text(""),
            session_title_renamed: None,
            query_policy: ClaudeTurnQueryPolicy {
                permission_mode: "default".to_owned(),
                install_permission_callback: true,
            },
            prompt_uuid: None,
        })
        .unwrap();
    assert!(runtime.active_provider_turn_id().is_some());
    let events = event_values(&mut runtime);
    let card = events
        .iter()
        .find(|event| event["turnItem"]["type"] == "approval_request")
        .expect("the continuation turn shows the approval card");
    assert_eq!(card["turnItem"]["runId"], "run:2");
    assert_eq!(card["turnItem"]["requestKind"], "command");
    assert_eq!(card["turnItem"]["prompt"], "ls");
    let ids = runtime.pending_runtime_request_ids();
    assert_eq!(ids.len(), 1);
    let (asked, result) = permission(
        runtime
            .respond_to_runtime_request(&json!({ "requestId": ids[0], "decision": "accept" }))
            .unwrap(),
    );
    assert_eq!(asked, request);
    assert_eq!(result["behavior"], "allow");
    assert_eq!(result["updatedInput"]["command"], "ls");
}

#[test]
fn an_elicitation_without_a_turn_waits_for_a_continuation_and_shows_its_card() {
    let mut runtime = started_with_approvals();
    runtime.handle_message(&result_frame("r-1", &[], 1));
    assert_eq!(runtime.active_provider_turn_id(), None);
    runtime.take_events();
    let request = json!({
        "mcp_server_name": "docs",
        "display_name": "Docs",
        "message": "Choose a folder"
    });
    let acceptance = json!({ "action": "accept", "content": { "folder": "src" } });
    assert_eq!(
        runtime
            .handle_elicitation("elicitation-1", &request, Some(acceptance.clone()))
            .unwrap(),
        ClaudeToolPermissionOutcome::AwaitingTurn
    );
    assert!(
        runtime.take_events().is_empty(),
        "no card is shown before the continuation turn"
    );
    assert!(runtime.pending_runtime_request_ids().is_empty());
    let requests = runtime.take_continuation_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].thread_id, "thread:1");
    assert_eq!(requests[0].native_thread_id, "native-1");

    let mut input = turn_input(2);
    input["providerThread"]["providerSessionId"] = json!("provider-session:1");
    input["message"] = json!({
        "text": "Background task completed.", "attachments": [],
        "createdBy": "agent", "creationSource": "provider"
    });
    runtime
        .start_turn(ClaudeTurnStart {
            input,
            prompt: ClaudePromptReservation::plain_text(""),
            session_title_renamed: None,
            query_policy: ClaudeTurnQueryPolicy {
                permission_mode: "default".to_owned(),
                install_permission_callback: true,
            },
            prompt_uuid: None,
        })
        .unwrap();
    let events = event_values(&mut runtime);
    let card = events
        .iter()
        .find(|event| event["turnItem"]["type"] == "approval_request")
        .expect("the continuation turn shows the elicitation card");
    assert_eq!(card["turnItem"]["runId"], "run:2");
    assert_eq!(card["turnItem"]["requestKind"], "mcp-elicitation");
    assert_eq!(card["turnItem"]["prompt"], "Choose a folder");
    assert_eq!(card["turnItem"]["appName"], "Docs");
    let ids = runtime.pending_runtime_request_ids();
    assert_eq!(ids.len(), 1);
    let answer = runtime
        .respond_to_runtime_request(&json!({ "requestId": ids[0], "decision": "accept" }))
        .unwrap();
    let ClaudeRequestAnswer::Callback { request_id, result } = answer else {
        panic!("an elicitation answers its callback");
    };
    assert_eq!(request_id, "elicitation-1");
    assert_eq!(result, acceptance);
}

#[test]
fn a_permission_request_without_a_turn_is_allowed_when_the_mode_allows_it() {
    let mut runtime = runtime();
    runtime.open_query("native-1", Some("acceptEdits"));
    let mut input = turn_input(1);
    input["providerThread"]["providerSessionId"] = json!("provider-session:1");
    runtime
        .start_turn(ClaudeTurnStart {
            input,
            prompt: ClaudePromptReservation::plain_text("hi"),
            session_title_renamed: None,
            query_policy: ClaudeTurnQueryPolicy {
                permission_mode: "acceptEdits".to_owned(),
                install_permission_callback: false,
            },
            prompt_uuid: None,
        })
        .unwrap();
    runtime.handle_message(&result_frame("r-1", &[], 1));
    assert_eq!(runtime.active_provider_turn_id(), None);
    runtime.take_events();
    let mut channel = ClaudeControlChannel::new();
    let request = cli_permission_request(
        &mut channel,
        json!({
            "subtype": "can_use_tool", "tool_name": "Bash",
            "input": { "command": "ls" }, "tool_use_id": "toolu_b"
        }),
    );
    assert_eq!(
        runtime.handle_tool_permission(&request).unwrap(),
        ClaudeToolPermissionOutcome::Answer(json!({
            "behavior": "allow",
            "updatedInput": { "command": "ls" },
            "toolUseID": "toolu_b"
        }))
    );
    assert!(runtime.take_continuation_requests().is_empty());
    assert!(runtime.take_events().is_empty());
}

// ---------------------------------------------------------------------------------------------
// stream_event deltas and timed flushes
// ---------------------------------------------------------------------------------------------

fn stream_event(event: Value) -> Value {
    json!({ "type": "stream_event", "event": event, "parent_tool_use_id": null, "session_id": "native-1" })
}

#[test]
fn streamed_text_flushes_as_running_and_is_cut_off_by_an_interrupt() {
    let mut runtime = started(1);
    runtime.take_events();
    runtime.handle_message(&stream_event(json!({ "type": "message_start", "message": {
        "id": "msg_1", "usage": { "input_tokens": 10, "output_tokens": 1,
            "cache_creation": { "ephemeral_5m_input_tokens": 5, "ephemeral_1h_input_tokens": 0 } }
    } })));
    let usage = event_values(&mut runtime);
    assert_eq!(usage.len(), 1);
    assert_eq!(
        usage[0]["providerTurn"]["tokenUsage"]["promptCacheExpiresAt"],
        "1970-01-01T00:05:00.002Z"
    );
    runtime.handle_message(&stream_event(
        json!({ "type": "message_delta", "usage": { "output_tokens": 7 } }),
    ));
    let usage = event_values(&mut runtime);
    assert_eq!(usage[0]["providerTurn"]["tokenUsage"]["outputTokens"], 7);
    assert_eq!(usage[0]["providerTurn"]["tokenUsage"]["usedTokens"], 17);

    runtime.handle_message(&stream_event(json!({
        "type": "content_block_start", "index": 0, "content_block": { "type": "text", "text": "Hel" }
    })));
    runtime.handle_message(&stream_event(json!({
        "type": "content_block_delta", "index": 0, "delta": { "type": "text_delta", "text": "lo" }
    })));
    assert!(runtime.take_events().is_empty());
    assert_eq!(runtime.next_delta_flush_at_ms(), Some(52));
    runtime.flush_due_deltas();
    assert!(runtime.take_events().is_empty(), "the flush is not due yet");

    runtime.host_mut().now_ms = 60;
    runtime.flush_due_deltas();
    let events = event_values(&mut runtime);
    assert_eq!(events.len(), 3);
    assert_eq!(events[0]["node"]["status"], "running");
    assert_eq!(events[0]["node"]["completedAt"], Value::Null);
    assert_eq!(events[1]["message"]["streaming"], true);
    assert_eq!(
        events[1]["message"]["createdAt"],
        "1970-01-01T00:00:00.002Z"
    );
    assert_eq!(
        events[1]["message"]["updatedAt"],
        "1970-01-01T00:00:00.060Z"
    );
    assert_eq!(events[2]["turnItem"]["text"], "Hello");
    assert_eq!(events[2]["turnItem"]["status"], "running");
    assert_eq!(runtime.next_delta_flush_at_ms(), None);

    runtime
        .interrupt_turn(&json!({
            "providerThread": { "id": "provider-thread:1" },
            "providerTurnId": runtime.active_provider_turn_id().unwrap(),
        }))
        .unwrap();
    runtime.query_exited(ClaudeQueryExit::default());
    let events = event_values(&mut runtime);
    let cut_off = events
        .iter()
        .find(|event| {
            event["type"] == "turn_item.updated" && event["turnItem"]["type"] == "assistant_message"
        })
        .unwrap();
    assert_eq!(cut_off["turnItem"]["status"], "interrupted");
    assert_eq!(cut_off["turnItem"]["text"], "Hello");
    assert_eq!(cut_off["turnItem"]["streaming"], false);
    assert_eq!(events.last().unwrap()["status"], "interrupted");
}

#[test]
fn streamed_thinking_completes_at_its_block_stop() {
    let mut runtime = started(1);
    runtime.take_events();
    runtime.handle_message(&stream_event(
        json!({ "type": "message_start", "message": { "id": "msg_1" } }),
    ));
    runtime.handle_message(&stream_event(json!({
        "type": "content_block_start", "index": 0, "content_block": { "type": "thinking", "thinking": "" }
    })));
    runtime.handle_message(&stream_event(json!({
        "type": "content_block_delta", "index": 0, "delta": { "type": "thinking_delta", "thinking": "Plan" }
    })));
    runtime.handle_message(&stream_event(
        json!({ "type": "content_block_stop", "index": 0 }),
    ));
    let events = event_values(&mut runtime);
    // message_start without input tokens reports no usage.
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0]["turnItem"]["id"],
        "turn-item:provider:claudeAgent:native-item:msg_1%3Athinking%3A0"
    );
    assert_eq!(events[0]["turnItem"]["text"], "Plan");
    assert_eq!(events[0]["turnItem"]["status"], "completed");
    // The scheduled flush still fires (as Node's timer does) and finds nothing to emit.
    runtime.host_mut().now_ms = 60;
    runtime.flush_due_deltas();
    assert!(runtime.take_events().is_empty());
}

#[test]
fn the_first_request_reports_the_connecting_phase() {
    let mut runtime = started(1);
    runtime.set_provider_session(
        json!({ "id": "provider-session:1", "status": "ready", "updatedAt": "x" }),
    );
    runtime.take_events();
    let requesting = json!({ "type": "system", "subtype": "status", "status": "requesting", "session_id": "native-1" });
    runtime.handle_message(&requesting);
    runtime
        .handle_message(&json!({ "type": "system", "subtype": "task_progress", "task_id": "t" }));
    runtime.handle_message(&stream_event(
        json!({ "type": "message_start", "message": { "id": "msg_1" } }),
    ));
    // A later request of the same turn is not startup.
    runtime.handle_message(&requesting);
    let events = event_values(&mut runtime);
    assert_eq!(
        events,
        [
            json!({ "type": "provider_session.updated", "driver": "claudeAgent", "providerSession": {
                "id": "provider-session:1", "status": "ready", "updatedAt": "1970-01-01T00:00:00.002Z",
                "startupPhase": "connecting"
            } }),
            json!({ "type": "provider_session.updated", "driver": "claudeAgent", "providerSession": {
                "id": "provider-session:1", "status": "ready", "updatedAt": "1970-01-01T00:00:00.002Z"
            } }),
        ]
    );
}

#[test]
fn replays_a_rollback_and_a_third_turn() {
    assert_replay("thread_rollback");
}

#[test]
fn replays_a_steer_into_the_running_turn() {
    assert_replay("message_steering");
}

#[test]
fn replays_provider_retries_ending_in_a_usage_limit() {
    assert_replay("usage_limit");
}

// ---------------------------------------------------------------------------------------------
// Prompt-echo gating
// ---------------------------------------------------------------------------------------------

fn start_echoed_turn(
    runtime: &mut ClaudeSessionRuntime<TestHost>,
    ordinal: u64,
    prompt_uuid: &str,
    query_policy: ClaudeTurnQueryPolicy,
) {
    let mut input = turn_input(ordinal);
    input["providerThread"]["providerSessionId"] = json!("provider-session:1");
    runtime
        .start_turn(ClaudeTurnStart {
            input,
            prompt: ClaudePromptReservation::plain_text("hi"),
            session_title_renamed: None,
            query_policy,
            prompt_uuid: Some(prompt_uuid.to_owned()),
        })
        .unwrap();
    runtime.take_events();
}

fn root_text(uuid: &str, text: &str) -> Value {
    json!({ "type": "assistant", "uuid": uuid, "parent_tool_use_id": null, "message": {
        "id": format!("msg_{uuid}"), "role": "assistant", "model": "claude-sonnet-4-6",
        "content": [{ "type": "text", "text": text }]
    } })
}

fn echo(prompt_uuid: &str) -> Value {
    json!({ "type": "system", "subtype": "thinking_tokens", "user_message_uuid": prompt_uuid })
}

fn result_frame(uuid: &str, echoed: &[&str], num_turns: u64) -> Value {
    json!({
        "type": "result", "subtype": "success", "is_error": false, "result": "",
        "num_turns": num_turns, "uuid": uuid, "session_id": "native-1",
        "usage": {}, "modelUsage": {}, "user_message_uuids": echoed
    })
}

fn types_of(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .map(|event| event["type"].as_str().unwrap_or_default().to_owned())
        .collect()
}

fn assistant_texts(events: &[Value]) -> Vec<String> {
    events
        .iter()
        .filter(|event| {
            event["type"] == "turn_item.updated" && event["turnItem"]["type"] == "assistant_message"
        })
        .map(|event| {
            event["turnItem"]["text"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        })
        .collect()
}

/// A query whose CLI echoed its first prompt before any output (`promptEchoMode: "early"`),
/// with that first turn completed.
fn early_echoing_query() -> ClaudeSessionRuntime<TestHost> {
    let mut runtime = runtime();
    runtime.open_query("native-1", Some("default"));
    start_echoed_turn(&mut runtime, 1, "p-1", ClaudeTurnQueryPolicy::default());
    runtime.handle_message(&echo("p-1"));
    runtime.handle_message(&root_text("a-1", "first"));
    runtime.handle_message(&result_frame("r-1", &["p-1"], 1));
    assert_eq!(
        runtime.query.as_ref().map(|query| query.prompt_echo_mode),
        Some(ClaudePromptEchoMode::Early)
    );
    assert_eq!(runtime.active_provider_turn_id(), None);
    runtime.take_events();
    runtime
}

#[test]
fn an_early_echoing_cli_holds_root_output_until_the_prompt_echo() {
    let mut runtime = early_echoing_query();
    start_echoed_turn(&mut runtime, 2, "p-2", ClaudeTurnQueryPolicy::default());
    runtime.handle_message(&root_text("a-2", "second"));
    assert_eq!(event_values(&mut runtime), Vec::<Value>::new());
    assert!(runtime.holds_frames_for_echo());
    runtime.handle_message(&echo("p-2"));
    let events = event_values(&mut runtime);
    assert_eq!(assistant_texts(&events), vec!["second".to_owned()]);
    assert!(!runtime.holds_frames_for_echo());
    // Once confirmed, output is no longer held.
    runtime.handle_message(&root_text("a-3", "third"));
    assert_eq!(
        assistant_texts(&event_values(&mut runtime)),
        vec!["third".to_owned()]
    );
}

#[test]
fn the_turns_own_result_releases_held_output_before_it_settles() {
    let mut runtime = early_echoing_query();
    start_echoed_turn(&mut runtime, 2, "p-2", ClaudeTurnQueryPolicy::default());
    runtime.handle_message(&root_text("a-2", "second"));
    // A lifecycle result of another prompt that ran no turn keeps the frames held.
    runtime.handle_message(&result_frame("r-other", &["p-other"], 0));
    assert_eq!(event_values(&mut runtime), Vec::<Value>::new());
    assert!(runtime.holds_frames_for_echo());
    runtime.handle_message(&result_frame("r-2", &[], 1));
    let events = event_values(&mut runtime);
    assert_eq!(assistant_texts(&events), vec!["second".to_owned()]);
    assert_eq!(events.last().unwrap()["type"], "turn.terminal");
    assert_eq!(events.last().unwrap()["status"], "completed");
}

#[test]
fn a_result_echoing_another_prompt_does_not_settle_the_turn() {
    let mut runtime = runtime();
    runtime.open_query("native-1", Some("default"));
    start_echoed_turn(&mut runtime, 1, "p-1", ClaudeTurnQueryPolicy::default());
    // This CLI echoes only on results: output streams before the echo.
    runtime.handle_message(&root_text("a-1", "first"));
    assert_eq!(
        assistant_texts(&event_values(&mut runtime)),
        vec!["first".to_owned()]
    );
    runtime.handle_message(&result_frame("r-1", &["p-1"], 1));
    assert_eq!(
        runtime.query.as_ref().map(|query| query.prompt_echo_mode),
        Some(ClaudePromptEchoMode::ResultOnly)
    );
    runtime.take_events();
    start_echoed_turn(&mut runtime, 2, "p-2", ClaudeTurnQueryPolicy::default());
    runtime.handle_message(&root_text("a-2", "peer"));
    runtime.handle_message(&result_frame("r-peer", &["p-peer"], 1));
    let events = event_values(&mut runtime);
    assert_eq!(assistant_texts(&events), vec!["peer".to_owned()]);
    assert!(!types_of(&events).contains(&"turn.terminal".to_owned()));
    assert!(runtime.active_provider_turn_id().is_some());
    runtime.handle_message(&result_frame("r-2", &["p-2"], 1));
    let events = event_values(&mut runtime);
    assert_eq!(events.last().unwrap()["status"], "completed");
}

#[test]
fn a_prompt_completed_without_a_turn_fails_the_turn() {
    let mut runtime = runtime();
    runtime.open_query("native-1", Some("default"));
    start_echoed_turn(&mut runtime, 1, "p-1", ClaudeTurnQueryPolicy::default());
    runtime.handle_message(
        &json!({ "type": "command_lifecycle", "command_uuid": "p-1", "state": "queued" }),
    );
    assert_eq!(
        runtime.query.as_ref().map(|query| query.prompt_echo_mode),
        Some(ClaudePromptEchoMode::Acknowledged)
    );
    runtime.handle_message(
        &json!({ "type": "command_lifecycle", "command_uuid": "p-1", "state": "completed" }),
    );
    let events = event_values(&mut runtime);
    let terminal = events.last().unwrap();
    assert_eq!(terminal["type"], "turn.terminal");
    assert_eq!(terminal["status"], "failed");
    assert_eq!(
        terminal["failure"]["message"],
        "Claude acknowledged the message but never started a turn for it."
    );
    assert_eq!(terminal["failure"]["class"], "provider_error");
    assert_eq!(runtime.active_provider_turn_id(), None);
}

#[test]
fn a_started_prompt_that_completes_is_not_a_failure() {
    let mut runtime = runtime();
    runtime.open_query("native-1", Some("default"));
    start_echoed_turn(&mut runtime, 1, "p-1", ClaudeTurnQueryPolicy::default());
    for state in ["queued", "started", "completed"] {
        runtime.handle_message(
            &json!({ "type": "command_lifecycle", "command_uuid": "p-1", "state": state }),
        );
    }
    assert!(runtime.active_provider_turn_id().is_some());
    assert!(!types_of(&event_values(&mut runtime)).contains(&"turn.terminal".to_owned()));
}

#[test]
fn a_tool_request_shows_held_output_before_its_card() {
    let mut runtime = early_echoing_query();
    start_echoed_turn(
        &mut runtime,
        2,
        "p-2",
        ClaudeTurnQueryPolicy {
            permission_mode: "default".to_owned(),
            install_permission_callback: true,
        },
    );
    runtime.handle_message(&json!({ "type": "assistant", "uuid": "a-2", "parent_tool_use_id": null, "message": {
        "id": "msg_2", "role": "assistant", "model": "claude-sonnet-4-6",
        "content": [{ "type": "tool_use", "id": "toolu_1", "name": "Bash", "input": { "command": "ls" } }]
    } }));
    // A frame of the held tool use is held with it.
    runtime.handle_message(&json!({
        "type": "system", "subtype": "task_progress", "tool_use_id": "toolu_1", "task_id": "t-1"
    }));
    assert_eq!(event_values(&mut runtime), Vec::<Value>::new());
    let mut channel = ClaudeControlChannel::new();
    let request = cli_permission_request(
        &mut channel,
        json!({
            "subtype": "can_use_tool", "tool_name": "Bash",
            "input": { "command": "ls" }, "tool_use_id": "toolu_1"
        }),
    );
    let outcome = runtime.handle_tool_permission(&request).unwrap();
    assert!(matches!(
        outcome,
        ClaudeToolPermissionOutcome::Pending { .. }
    ));
    let events = event_values(&mut runtime);
    assert_eq!(
        types_of(&events),
        [
            "node.updated",
            "turn_item.updated",
            "node.updated",
            "turn_item.updated",
            "runtime_request.updated"
        ]
    );
    assert_eq!(events[1]["turnItem"]["type"], "command_execution");
    assert!(!runtime.holds_frames_for_echo());
}

#[test]
fn a_resumed_turn_waits_for_no_echo() {
    let mut runtime = early_echoing_query();
    let mut input = turn_input(2);
    input["resume"] = json!(true);
    runtime
        .start_turn(ClaudeTurnStart {
            input,
            prompt: ClaudePromptReservation::plain_text("hi"),
            session_title_renamed: None,
            query_policy: ClaudeTurnQueryPolicy::default(),
            prompt_uuid: Some("p-2".to_owned()),
        })
        .unwrap();
    runtime.take_events();
    runtime.handle_message(&root_text("a-2", "resumed"));
    assert_eq!(
        assistant_texts(&event_values(&mut runtime)),
        vec!["resumed".to_owned()]
    );
}

#[test]
fn held_output_is_shown_when_the_query_ends() {
    let mut runtime = early_echoing_query();
    start_echoed_turn(&mut runtime, 2, "p-2", ClaudeTurnQueryPolicy::default());
    runtime.handle_message(&root_text("a-2", "last words"));
    runtime.query_exited(ClaudeQueryExit::default());
    let events = event_values(&mut runtime);
    assert_eq!(assistant_texts(&events), vec!["last words".to_owned()]);
    assert_eq!(events.last().unwrap()["status"], "failed");
}

// ---------------------------------------------------------------------------------------------
// Plan projections (mirrors the TS "plan lifecycle" adapter test)
// ---------------------------------------------------------------------------------------------

fn tool_uses(uuid: &str, tools: Value) -> Value {
    json!({ "type": "assistant", "uuid": uuid, "parent_tool_use_id": null, "message": {
        "id": format!("msg_{uuid}"), "role": "assistant", "model": "claude-sonnet-4-6",
        "content": tools.as_array().unwrap().iter().map(|tool| json!({
            "type": "tool_use", "id": tool["id"], "name": tool["name"], "input": tool["input"]
        })).collect::<Vec<_>>()
    } })
}

fn tool_results(uuid: &str, ids: &[&str]) -> Value {
    json!({ "type": "user", "uuid": uuid, "parent_tool_use_id": null, "message": {
        "role": "user",
        "content": ids.iter().map(|id| json!({ "type": "tool_result", "tool_use_id": id, "content": "ok" })).collect::<Vec<_>>()
    } })
}

#[test]
fn todo_lists_and_proposed_plans_project_and_supersede() {
    let mut runtime = runtime();
    runtime.open_query("native-1", Some("default"));
    start_echoed_turn(&mut runtime, 1, "p-1", ClaudeTurnQueryPolicy::default());
    let todo_1 = json!([{ "id": "tool-todo-1", "name": "TodoWrite",
        "input": { "todos": [{ "content": "Inspect", "status": "in_progress" }] } }]);
    runtime.handle_message(&tool_uses("a-1", todo_1.clone()));
    runtime.handle_message(&tool_uses("a-1", todo_1));
    runtime.handle_message(&tool_results("u-1", &["tool-todo-1"]));
    runtime.handle_message(&result_frame("r-1", &["p-1"], 1));
    assert_eq!(runtime.active_provider_turn_id(), None);

    start_echoed_turn(
        &mut runtime,
        2,
        "p-2",
        ClaudeTurnQueryPolicy {
            permission_mode: "plan".to_owned(),
            install_permission_callback: true,
        },
    );
    runtime.host_mut().uuids = VecDeque::from([
        "uuid-a".to_owned(),
        "uuid-b".to_owned(),
        "uuid-c".to_owned(),
    ]);
    let markdown = "# Ready to implement\n\n1. Ship it.";
    let mut channel = ClaudeControlChannel::new();
    let request = cli_permission_request(
        &mut channel,
        json!({
            "subtype": "can_use_tool", "tool_name": "ExitPlanMode",
            "input": { "plan": markdown }, "tool_use_id": "tool-exit-plan-1"
        }),
    );
    let ClaudeToolPermissionOutcome::Answer(answer) =
        runtime.handle_tool_permission(&request).unwrap()
    else {
        panic!("ExitPlanMode is answered at once");
    };
    assert_eq!(answer["behavior"], "deny");
    runtime.handle_message(&tool_uses(
        "a-2",
        json!([
            { "id": "tool-todo-2", "name": "TodoWrite",
              "input": { "todos": [{ "content": "Inspect", "status": "completed" }] } },
            { "id": "tool-exit-plan-1", "name": "ExitPlanMode", "input": { "plan": markdown } }
        ]),
    ));
    runtime.handle_message(&tool_results("u-2", &["tool-todo-2", "tool-exit-plan-1"]));
    runtime.handle_message(&tool_uses(
        "a-3",
        json!([{ "id": "tool-todo-3", "name": "TodoWrite",
            "input": { "todos": [{ "content": "Implement", "status": "pending" }] } }]),
    ));
    runtime.handle_message(&tool_results("u-3", &["tool-todo-3"]));
    runtime.handle_message(&result_frame("r-2", &["p-2"], 1));
    let events = event_values(&mut runtime);

    // Last update per id, in first-seen order (the TS test's Maps).
    let latest = |kind: &str, key: &str| -> Vec<Value> {
        let mut order: Vec<String> = Vec::new();
        let mut by_id: HashMap<String, Value> = HashMap::new();
        for event in events.iter().filter(|event| event["type"] == kind) {
            let value = event[key].clone();
            let id = value["id"].as_str().unwrap().to_owned();
            if !by_id.contains_key(&id) {
                order.push(id.clone());
            }
            by_id.insert(id, value);
        }
        order
            .into_iter()
            .map(|id| by_id.remove(&id).unwrap())
            .collect()
    };
    let items = latest("turn_item.updated", "turnItem");
    let todo_items: Vec<&Value> = items
        .iter()
        .filter(|item| item["type"] == "todo_list")
        .collect();
    assert_eq!(
        todo_items.len(),
        2,
        "turn 2's todo lists (turn 1's was taken earlier)"
    );
    assert_eq!(todo_items[0]["status"], "completed");
    assert_eq!(
        todo_items[0]["steps"],
        json!([{ "id": "todo-0", "text": "Inspect", "status": "completed" }])
    );
    assert_eq!(
        todo_items[1]["steps"],
        json!([{ "id": "todo-0", "text": "Implement", "status": "pending" }])
    );
    let proposed: Vec<&Value> = items
        .iter()
        .filter(|item| item["type"] == "proposed_plan")
        .collect();
    assert_eq!(proposed.len(), 1);
    assert_eq!(proposed[0]["markdown"], markdown);
    assert_eq!(proposed[0]["streaming"], false);
    assert!(items.iter().any(|item| item["type"] == "dynamic_tool"
        && item["nativeItemRef"]["nativeId"] == "tool-exit-plan-1"));
    let plans = latest("plan.updated", "plan");
    let todo_statuses: Vec<&Value> = plans
        .iter()
        .filter(|plan| plan["kind"] == "todo_list")
        .map(|plan| &plan["status"])
        .collect();
    assert_eq!(
        todo_statuses,
        [&json!("superseded"), &json!("superseded"), &json!("active")]
    );
    let proposed_plan = plans
        .iter()
        .find(|plan| plan["kind"] == "proposed_plan")
        .unwrap();
    assert_eq!(proposed_plan["status"], "active");
    assert_eq!(proposed_plan["markdown"], markdown);
    assert_eq!(
        proposed_plan["id"],
        "plan:thread:thread%3A1:provider:claudeAgent:run:run%3A2:uuid-a"
    );
    // The projection's node, plan and turn item come in that order.
    let first_plan = events
        .iter()
        .position(|event| {
            event["type"] == "plan.updated" && event["plan"]["kind"] == "proposed_plan"
        })
        .unwrap();
    assert_eq!(events[first_plan - 1]["node"]["kind"], "plan");
    assert_eq!(events[first_plan + 1]["turnItem"]["type"], "proposed_plan");
}

#[test]
fn a_proposed_plan_of_a_held_call_waits_for_the_call() {
    let mut runtime = early_echoing_query();
    start_echoed_turn(
        &mut runtime,
        2,
        "p-2",
        ClaudeTurnQueryPolicy {
            permission_mode: "plan".to_owned(),
            install_permission_callback: true,
        },
    );
    runtime.handle_message(&tool_uses(
        "a-2",
        json!([{ "id": "tool-exit-plan-1", "name": "ExitPlanMode", "input": { "plan": "Plan" } }]),
    ));
    let mut channel = ClaudeControlChannel::new();
    let request = cli_permission_request(
        &mut channel,
        json!({
            "subtype": "can_use_tool", "tool_name": "ExitPlanMode",
            "input": { "plan": "Plan" }, "tool_use_id": "tool-exit-plan-1"
        }),
    );
    runtime.handle_tool_permission(&request).unwrap();
    // ExitPlanMode releases nothing: the plan waits with its call.
    assert_eq!(event_values(&mut runtime), Vec::<Value>::new());
    runtime.handle_message(&echo("p-2"));
    let events = event_values(&mut runtime);
    assert_eq!(
        types_of(&events),
        [
            "node.updated",
            "turn_item.updated",
            "node.updated",
            "plan.updated",
            "turn_item.updated"
        ]
    );
    assert_eq!(events[4]["turnItem"]["markdown"], "Plan");
}

// ---------------------------------------------------------------------------------------------
// Steers
// ---------------------------------------------------------------------------------------------

fn steer(runtime: &mut ClaudeSessionRuntime<TestHost>, ordinal: u64, uuid: &str, text: &str) {
    let provider_turn_id = runtime.active_provider_turn_id().unwrap().to_owned();
    runtime
        .steer_turn(ClaudeSteerStart {
            input: json!({
                "threadId": "thread:1",
                "runId": format!("run:{ordinal}"),
                "providerThread": turn_input(ordinal)["providerThread"],
                "providerTurnId": provider_turn_id,
                "message": { "messageId": format!("message:{uuid}"), "text": text, "attachments": [] }
            }),
            steer_uuid: uuid.to_owned(),
            prompt: ClaudePromptReservation::plain_text(text),
        })
        .unwrap();
}

fn steer_statuses(events: &[Value]) -> Vec<(String, String)> {
    events
        .iter()
        .filter(|event| event["type"] == "steer.updated")
        .map(|event| {
            (
                event["messageId"].as_str().unwrap().to_owned(),
                event["status"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[test]
fn a_steer_is_pending_until_claude_echoes_it() {
    let mut runtime = runtime();
    runtime.open_query("native-1", Some("default"));
    start_echoed_turn(&mut runtime, 1, "p-1", ClaudeTurnQueryPolicy::default());
    runtime.handle_message(&echo("p-1"));
    runtime.take_events();
    steer(&mut runtime, 1, "s-1", "also this");
    let events = event_values(&mut runtime);
    assert_eq!(
        steer_statuses(&events),
        [("message:s-1".to_owned(), "pending".to_owned())]
    );
    // The steer's bytes join the attachment budget.
    assert_eq!(
        events[1]["providerThread"]["nativeMetadata"]["claudeAttachmentBudget"]["bytesUsed"],
        json!(4 + 11)
    );
    runtime.handle_message(&echo("s-1"));
    assert_eq!(
        steer_statuses(&event_values(&mut runtime)),
        [("message:s-1".to_owned(), "completed".to_owned())]
    );
}

#[test]
fn steering_refuses_another_turn_or_no_query() {
    let mut runtime = started(1);
    let error = runtime
        .steer_turn(ClaudeSteerStart {
            input: json!({ "providerTurnId": "other", "message": { "messageId": "m", "text": "x" } }),
            steer_uuid: "s".to_owned(),
            prompt: ClaudePromptReservation::default(),
        })
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Claude provider turn other is not the active turn."
    );
    runtime.query_exited(ClaudeQueryExit::default());
    let error = runtime
        .steer_turn(ClaudeSteerStart {
            input: json!({ "providerThread": { "id": "pt" }, "providerTurnId": "other" }),
            steer_uuid: "s".to_owned(),
            prompt: ClaudePromptReservation::default(),
        })
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Claude provider thread pt has no live query."
    );
}

#[test]
fn a_result_before_the_steer_is_read_is_held_for_the_steers_answer() {
    let mut runtime = runtime();
    runtime.open_query("native-1", Some("default"));
    start_echoed_turn(&mut runtime, 1, "p-1", ClaudeTurnQueryPolicy::default());
    runtime.handle_message(&echo("p-1"));
    runtime.handle_message(&root_text("a-1", "first answer"));
    steer(&mut runtime, 1, "s-1", "also this");
    runtime.take_events();
    // Claude ends its native turn on the first answer; the steer is still unread.
    runtime.handle_message(&result_frame("r-1", &["p-1"], 1));
    let events = event_values(&mut runtime);
    assert_eq!(
        types_of(&events),
        ["node.updated", "message.updated", "turn_item.updated"]
    );
    assert_eq!(events[2]["turnItem"]["phase"], "final_answer");
    assert_eq!(events[2]["turnItem"]["text"], "first answer");
    assert!(runtime.active_provider_turn_id().is_some());
    // The steer's answer settles the turn.
    runtime.handle_message(&echo("s-1"));
    runtime.handle_message(&root_text("a-2", "steered answer"));
    runtime.handle_message(&result_frame("r-2", &["s-1"], 1));
    let events = event_values(&mut runtime);
    assert_eq!(
        steer_statuses(&events),
        [("message:s-1".to_owned(), "completed".to_owned())]
    );
    assert_eq!(assistant_texts(&events), ["steered answer".to_owned()]);
    assert_eq!(events.last().unwrap()["status"], "completed");
}

#[test]
fn a_steer_claude_drops_unread_refunds_its_bytes_and_settles_a_held_result() {
    let mut runtime = runtime();
    runtime.open_query("native-1", Some("default"));
    start_echoed_turn(&mut runtime, 1, "p-1", ClaudeTurnQueryPolicy::default());
    runtime.handle_message(&echo("p-1"));
    steer(&mut runtime, 1, "s-1", "also this");
    runtime.handle_message(&result_frame("r-1", &["p-1"], 1));
    runtime.take_events();
    runtime.handle_message(
        &json!({ "type": "command_lifecycle", "command_uuid": "s-1", "state": "cancelled" }),
    );
    let events = event_values(&mut runtime);
    // The refund is persisted, then the held result completes the turn; the steer stays
    // pending for the orchestrator to send again.
    assert_eq!(
        events[0]["providerThread"]["nativeMetadata"]["claudeAttachmentBudget"]["bytesUsed"],
        json!(4)
    );
    assert_eq!(steer_statuses(&events), Vec::<(String, String)>::new());
    assert_eq!(events.last().unwrap()["status"], "completed");
}

#[test]
fn a_steering_abort_cuts_off_the_reply_and_ends_no_turn() {
    let mut runtime = runtime();
    runtime.open_query("native-1", Some("default"));
    start_echoed_turn(&mut runtime, 1, "p-1", ClaudeTurnQueryPolicy::default());
    runtime.handle_message(&echo("p-1"));
    runtime.handle_message(&root_text("a-1", "partial answer"));
    steer(&mut runtime, 1, "s-1", "stop, do this");
    runtime.take_events();
    runtime.handle_message(&json!({
        "type": "result", "subtype": "error_during_execution", "is_error": true,
        "terminal_reason": "aborted_streaming", "num_turns": 1, "uuid": "r-abort",
        "session_id": "native-1", "usage": { "input_tokens": 5, "output_tokens": 2 }, "modelUsage": {}
    }));
    let events = event_values(&mut runtime);
    assert_eq!(
        types_of(&events),
        ["node.updated", "message.updated", "turn_item.updated"]
    );
    assert_eq!(events[2]["turnItem"]["status"], "interrupted");
    assert_eq!(events[2]["turnItem"]["text"], "partial answer");
    assert!(runtime.active_provider_turn_id().is_some());
}

#[test]
fn a_stopped_turn_notes_steers_an_echoing_cli_never_confirmed() {
    let mut runtime = runtime();
    runtime.open_query("native-1", Some("default"));
    start_echoed_turn(&mut runtime, 1, "p-1", ClaudeTurnQueryPolicy::default());
    runtime.handle_message(&echo("p-1"));
    steer(&mut runtime, 1, "s-1", "also this");
    runtime.take_events();
    let provider_turn_id = runtime.active_provider_turn_id().unwrap().to_owned();
    runtime
        .interrupt_turn(&json!({ "providerTurnId": provider_turn_id }))
        .unwrap();
    runtime.query_exited(ClaudeQueryExit::default());
    let events = event_values(&mut runtime);
    assert_eq!(
        steer_statuses(&events),
        [("message:s-1".to_owned(), "cancelled".to_owned())]
    );
    let notice = events
        .iter()
        .find(|event| event["turnItem"]["type"] == "system_notice")
        .unwrap();
    assert_eq!(notice["turnItem"]["title"], "Steer delivery not confirmed");
    assert_eq!(
        notice["turnItem"]["message"],
        "Claude did not confirm reading your steer before Stop. It may not have been delivered. Resend it if needed: \"also this\""
    );
    assert_eq!(notice["turnItem"]["nativeItemRef"]["strength"], "weak");
    assert_eq!(events.last().unwrap()["status"], "interrupted");
}

#[test]
fn a_full_access_turn_without_bypass_says_it_runs_with_approval_checks() {
    let mut runtime = runtime();
    runtime.open_query("native-1", Some("auto"));
    let mut input = turn_input(1);
    input["runtimePolicy"] =
        json!({ "cwd": null, "interactionMode": "default", "runtimeMode": "full-access" });
    let policy = crate::claude_query_options::claude_runtime_query_policy_for_runtime_policy(
        &input["runtimePolicy"],
        crate::claude_query_options::ClaudeBypassAvailability {
            bypass_disabled: true,
            auto_disabled: false,
        },
    )
    .unwrap();
    assert_eq!(policy.permission_mode, "auto");
    for ordinal in [1, 2] {
        let mut input = input.clone();
        input["attemptId"] = json!(format!("attempt:{ordinal}"));
        input["providerTurnOrdinal"] = json!(ordinal);
        runtime
            .start_turn(ClaudeTurnStart {
                input,
                prompt: ClaudePromptReservation::plain_text("hi"),
                session_title_renamed: None,
                query_policy: ClaudeTurnQueryPolicy::from(&policy),
                prompt_uuid: None,
            })
            .unwrap();
        let events = event_values(&mut runtime);
        let notices: Vec<&Value> = events
            .iter()
            .filter(|event| event["turnItem"]["type"] == "system_notice")
            .collect();
        if ordinal == 1 {
            // Once per app thread, before the running turn.
            assert_eq!(events[0]["type"], "turn_item.updated");
            assert_eq!(
                notices[0]["turnItem"]["message"],
                "T3 could not confirm Claude bypass permissions here, so Full access is running with approval checks."
            );
            assert_eq!(notices[0]["turnItem"]["ordinal"], 101);
        } else {
            assert!(notices.is_empty());
        }
        runtime.handle_message(&result_frame(&format!("r-{ordinal}"), &[], 1));
        runtime.take_events();
    }
}

// ---------------------------------------------------------------------------------------------
// Stall budgets
// ---------------------------------------------------------------------------------------------

const BUDGET_MS: i64 = 600_000;

fn requesting() -> Value {
    json!({ "type": "system", "subtype": "status", "status": "requesting", "uuid": "st-1" })
}

#[test]
fn an_answered_request_clears_the_watch() {
    let mut runtime = started(1);
    assert_eq!(runtime.next_stall_check_at_ms(), None);
    runtime.handle_message(&requesting());
    assert_eq!(runtime.next_stall_check_at_ms(), Some(2 + BUDGET_MS));
    // Another root frame answers it.
    runtime.handle_message(&root_text("a-1", "hi"));
    assert_eq!(runtime.next_stall_check_at_ms(), None);
    runtime.host_mut().now_ms = 2 + BUDGET_MS;
    assert_eq!(runtime.check_stalled_turn(), None);
}

#[test]
fn an_unanswered_request_stops_and_fails_the_turn() {
    let mut runtime = started(1);
    runtime.handle_message(&requesting());
    runtime.host_mut().now_ms = 1 + BUDGET_MS;
    assert_eq!(runtime.check_stalled_turn(), None);
    runtime.host_mut().now_ms = 2 + BUDGET_MS;
    let stalled = runtime.check_stalled_turn().unwrap();
    assert_eq!(
        stalled.kind,
        ClaudeStallKind::UnansweredRequest { since_ms: 2 }
    );
    assert_eq!(
        stalled.failure.message,
        "Claude sent nothing for 10 minutes. The API or a gateway in front of it is not responding."
    );
    assert_eq!(
        stalled.failure.code.as_deref(),
        Some("claude_request_unanswered")
    );
    // Fired once.
    assert_eq!(runtime.check_stalled_turn(), None);
    assert_eq!(runtime.next_stall_check_at_ms(), None);
    // The CLI did not confirm the stop: the caller closes the query.
    assert!(runtime.is_still_stalled(&stalled));
    runtime.take_events();
    runtime.stop_stalled_query();
    runtime.query_exited(ClaudeQueryExit::default());
    let events = event_values(&mut runtime);
    let terminal = events.last().unwrap();
    assert_eq!(terminal["status"], "failed");
    assert_eq!(terminal["failure"]["class"], "transport_error");
    assert_eq!(terminal["failure"]["code"], "claude_request_unanswered");
    assert_eq!(terminal["failure"]["retryable"], false);
}

#[test]
fn an_exhausted_retry_budget_fails_the_turn_with_the_retry() {
    let mut runtime = started(1);
    runtime.handle_message(&json!({
        "type": "system", "subtype": "api_retry", "attempt": 1, "max_retries": 10,
        "retry_delay_ms": 500, "error_status": 529, "error": "overloaded_error", "uuid": "rt-1"
    }));
    assert_eq!(runtime.next_stall_check_at_ms(), Some(2 + BUDGET_MS));
    runtime.host_mut().now_ms = 2 + BUDGET_MS;
    let stalled = runtime.check_stalled_turn().unwrap();
    assert_eq!(
        stalled.kind,
        ClaudeStallKind::ProviderRetry { started_at_ms: 2 }
    );
    assert_eq!(stalled.failure.retryable, Some(false));
    assert_eq!(stalled.failure.code.as_deref(), Some("api_error_529"));
    runtime.take_events();
    // The CLI confirms the stop with an interrupted result.
    runtime.handle_message(&json!({
        "type": "result", "subtype": "error_during_execution", "is_error": true,
        "num_turns": 1, "uuid": "r-1", "session_id": "native-1", "usage": {}, "modelUsage": {}
    }));
    let events = event_values(&mut runtime);
    // A failed turn shows no separate retry item; its terminal carries the retry.
    assert!(
        !events
            .iter()
            .any(|event| event["turnItem"]["type"] == "error")
    );
    let terminal = events.last().unwrap();
    assert_eq!(terminal["status"], "failed");
    assert_eq!(terminal["failure"]["code"], "api_error_529");
    assert_eq!(terminal["failure"]["retryable"], false);
    assert_eq!(
        terminal["retry"],
        json!({ "attempt": 1, "maxAttempts": 10, "retryDelayMs": 500 })
    );
}

#[test]
fn a_user_stop_keeps_its_interrupted_outcome() {
    let mut runtime = started(1);
    runtime.handle_message(&requesting());
    let provider_turn_id = runtime.active_provider_turn_id().unwrap().to_owned();
    runtime
        .interrupt_turn(&json!({ "providerTurnId": provider_turn_id }))
        .unwrap();
    runtime.host_mut().now_ms = 2 + BUDGET_MS;
    assert_eq!(runtime.check_stalled_turn(), None);
    runtime.query_exited(ClaudeQueryExit::default());
    assert_eq!(
        event_values(&mut runtime).last().unwrap()["status"],
        "interrupted"
    );
}

// ---------------------------------------------------------------------------------------------
// Subagents
// ---------------------------------------------------------------------------------------------

fn agent_launch(tool_use_id: &str) -> Value {
    json!({
        "type": "assistant",
        "uuid": format!("launch-{tool_use_id}"),
        "parent_tool_use_id": null,
        "message": {
            "id": "msg-root",
            "model": "claude-sonnet-4-6",
            "content": [{
                "type": "tool_use",
                "id": tool_use_id,
                "name": "Agent",
                "input": { "description": "Check", "prompt": "Check the file", "model": "haiku" }
            }]
        }
    })
}

fn task_started(task_id: &str, tool_use_id: &str) -> Value {
    json!({
        "type": "system",
        "subtype": "task_started",
        "uuid": format!("started-{task_id}"),
        "task_id": task_id,
        "tool_use_id": tool_use_id,
        "description": "Check",
        "prompt": "Check the file",
        "task_type": "local_agent"
    })
}

fn child_reply(tool_use_id: &str, text: &str) -> Value {
    json!({
        "type": "assistant",
        "uuid": format!("reply-{text}"),
        "parent_tool_use_id": tool_use_id,
        "message": {
            "id": format!("msg-{text}"),
            "model": "claude-haiku-4-5-20251001",
            "content": [{ "type": "text", "text": text }]
        }
    })
}

fn task_progress(task_id: &str, tool_use_id: &str, description: &str) -> Value {
    json!({
        "type": "system",
        "subtype": "task_progress",
        "uuid": format!("progress-{task_id}-{description}"),
        "task_id": task_id,
        "tool_use_id": tool_use_id,
        "description": description
    })
}

#[test]
fn a_nested_subagent_lists_its_progress_steps_until_it_streams_messages() {
    let mut runtime = started(1);
    runtime.handle_message(&agent_launch("toolu_outer"));
    runtime.handle_message(&task_started("outer", "toolu_outer"));
    let outer_child =
        of_type(&event_values(&mut runtime), "subagent.updated")[0]["subagent"]["childThreadId"]
            .as_str()
            .unwrap()
            .to_owned();
    runtime.handle_message(&task_progress(
        "outer",
        "toolu_outer",
        "Running Read the brief",
    ));

    // A nested Agent call launched by the outer subagent.
    let nested_launch = json!({
        "type": "assistant",
        "uuid": "launch-toolu_nested",
        "parent_tool_use_id": "toolu_outer",
        "message": {
            "id": "msg-root",
            "model": "claude-sonnet-4-6",
            "content": [{
                "type": "tool_use", "id": "toolu_nested", "name": "Agent",
                "input": { "description": "Nested", "prompt": "Look deeper" }
            }]
        }
    });
    runtime.handle_message(&nested_launch);
    let mut nested_started = task_started("nested", "toolu_nested");
    nested_started["spawn_depth"] = json!(2);
    runtime.handle_message(&nested_started);
    let events = event_values(&mut runtime);
    let nested_child =
        of_type(&events, "subagent.updated").last().unwrap()["subagent"]["childThreadId"]
            .as_str()
            .unwrap()
            .to_owned();
    assert_ne!(nested_child, outer_child);

    runtime.handle_message(&task_progress(
        "nested",
        "toolu_nested",
        "Running Read the plan",
    ));
    runtime.handle_message(&task_progress(
        "nested",
        "toolu_nested",
        "Running Read the plan",
    ));
    runtime.handle_message(&task_progress(
        "nested",
        "toolu_nested",
        "Running Grep for handler",
    ));
    let events = event_values(&mut runtime);
    let latest = |events: &[Value]| {
        let mut titles: Vec<(String, String)> = Vec::new();
        for event in events {
            let item = &event["turnItem"];
            if event["type"] != "turn_item.updated" || item["threadId"] != nested_child.as_str() {
                continue;
            }
            let Some(title) = item["title"].as_str() else {
                continue;
            };
            let status = item["status"].as_str().unwrap_or_default().to_owned();
            if let Some(existing) = titles.iter_mut().find(|(known, _)| known == title) {
                existing.1 = status;
            } else {
                titles.push((title.to_owned(), status));
            }
        }
        titles
    };
    assert_eq!(
        latest(&events),
        [
            ("Running Read the plan".to_owned(), "completed".to_owned()),
            ("Running Grep for handler".to_owned(), "running".to_owned()),
        ]
    );
    // The outer (not nested) subagent does not get progress steps of its own.
    assert!(
        of_type(&events, "turn_item.updated")
            .iter()
            .all(|event| event["turnItem"]["threadId"] != outer_child.as_str())
    );

    runtime.handle_message(&child_reply("toolu_nested", "Found the handler"));
    runtime.handle_message(&task_progress(
        "nested",
        "toolu_nested",
        "Running Bash tests",
    ));
    let events = event_values(&mut runtime);
    let steps = latest(&events);
    assert_eq!(
        steps,
        [(
            "Running Grep for handler".to_owned(),
            "completed".to_owned()
        )]
    );
}

fn of_type<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events
        .iter()
        .filter(|event| event["type"] == kind)
        .collect()
}

#[test]
fn subagent_frames_wait_for_their_task_started() {
    let mut runtime = started(1);
    runtime.handle_message(&agent_launch("toolu_agent"));
    let launched = event_values(&mut runtime);
    assert!(of_type(&launched, "subagent.updated").is_empty());
    // The child's reply arrives before the CLI reports its task.
    runtime.handle_message(&child_reply("toolu_agent", "CHILD_REPLY"));
    assert!(event_values(&mut runtime).is_empty());
    runtime.handle_message(&task_started("task-1", "toolu_agent"));
    let events = event_values(&mut runtime);
    let types: Vec<&str> = events
        .iter()
        .map(|event| event["type"].as_str().unwrap())
        .collect();
    assert_eq!(types[0], "app_thread.created");
    let subagent = &of_type(&events, "subagent.updated")[0]["subagent"];
    assert_eq!(subagent["status"], "running");
    // The launch asked for haiku, but the held reply already reported the model the child
    // runs on, which replaces it.
    assert_eq!(subagent["model"], "claude-haiku-4-5");
    let child_thread = subagent["childThreadId"].as_str().unwrap();
    let reply = of_type(&events, "message.updated")
        .into_iter()
        .find(|event| event["message"]["text"] == "CHILD_REPLY")
        .expect("the held reply is released");
    assert_eq!(reply["message"]["threadId"], child_thread);
    assert_eq!(reply["message"]["runId"], Value::Null);
    // A released frame does not report its model again.
    assert_eq!(of_type(&events, "subagent.updated").len(), 1);
}

#[test]
fn a_nested_named_agent_gets_its_model_from_its_transcript() {
    let mut runtime = started(1);
    runtime.handle_message(&json!({
        "type": "assistant",
        "uuid": "launch-outer",
        "parent_tool_use_id": null,
        "message": {
            "id": "msg-root",
            "model": "claude-opus-5-6",
            "content": [{
                "type": "tool_use",
                "id": "toolu_outer",
                "name": "Agent",
                "input": { "description": "Review", "prompt": "Review", "model": "opus" }
            }]
        }
    }));
    runtime.handle_message(&json!({
        "type": "assistant",
        "uuid": "launch-inner",
        "parent_tool_use_id": "toolu_outer",
        "message": {
            "id": "msg-outer",
            "model": "opus",
            "content": [{
                "type": "tool_use",
                "id": "toolu_inner",
                "name": "Agent",
                "input": { "description": "Test", "prompt": "Test", "subagent_type": "worker" }
            }]
        }
    }));
    runtime.handle_message(&task_started("outer", "toolu_outer"));
    runtime.handle_message(&json!({
        "type": "system", "subtype": "task_started", "uuid": "started-inner",
        "task_id": "inner", "tool_use_id": "toolu_inner", "description": "Test",
        "prompt": "Test", "task_type": "local_agent", "spawn_depth": 2
    }));
    event_values(&mut runtime);
    runtime.handle_message(&json!({
        "type": "system", "subtype": "task_progress", "uuid": "progress-1",
        "task_id": "inner", "description": "First progress"
    }));
    let events = event_values(&mut runtime);
    let first = of_type(&events, "subagent.updated")
        .into_iter()
        .find(|event| event["subagent"]["nativeTaskRef"]["nativeId"] == "inner")
        .expect("the nested subagent");
    assert_eq!(first["subagent"]["model"], Value::Null);
    assert!(first["subagent"].get("modelSelection").is_none());

    let next = runtime
        .subagent_lookups(std::iter::once(&json!({
            "type": "system", "subtype": "task_progress", "uuid": "progress-2",
            "task_id": "inner", "description": "Later progress"
        })))
        .models;
    assert_eq!(next, vec!["inner".to_owned()]);
    runtime.provide_subagent_model("inner", "claude-haiku-4-5-20251001".to_owned());
    runtime.handle_message(&json!({
        "type": "system", "subtype": "task_progress", "uuid": "progress-2",
        "task_id": "inner", "description": "Later progress"
    }));
    let events = event_values(&mut runtime);
    let running = of_type(&events, "subagent.updated")
        .into_iter()
        .find(|event| event["subagent"]["nativeTaskRef"]["nativeId"] == "inner")
        .expect("the nested subagent update");
    assert_eq!(running["subagent"]["status"], "running");
    assert_eq!(running["subagent"]["model"], "claude-haiku-4-5");
    assert_eq!(
        running["subagent"]["modelSelection"]["model"],
        "claude-haiku-4-5"
    );
}

#[test]
fn subagent_tool_calls_run_in_the_child_thread_and_end_with_the_process() {
    let mut runtime = started(1);
    runtime.handle_message(&agent_launch("toolu_agent"));
    runtime.handle_message(&task_started("task-1", "toolu_agent"));
    event_values(&mut runtime);
    runtime.handle_message(&json!({
        "type": "assistant",
        "uuid": "child-call",
        "parent_tool_use_id": "toolu_agent",
        "message": {
            "id": "msg-child",
            "model": "claude-haiku-4-5",
            "content": [{ "type": "tool_use", "id": "toolu_read", "name": "Read", "input": { "file_path": "a.txt" } }]
        }
    }));
    let events = event_values(&mut runtime);
    let node = &of_type(&events, "node.updated")[0]["node"];
    assert_eq!(node["kind"], "tool_call");
    assert_eq!(node["runId"], Value::Null);
    assert_eq!(node["providerTurnId"], Value::Null);
    let item = &of_type(&events, "turn_item.updated")[0]["turnItem"];
    // Child items count from 100: the prompt is 100.
    assert_eq!(item["ordinal"], 101);
    // The process exits mid-subagent: its call and the subagent fail with it.
    runtime.query_exited(ClaudeQueryExit::default());
    let events = event_values(&mut runtime);
    let ended_call = of_type(&events, "node.updated")
        .into_iter()
        .find(|event| event["node"]["kind"] == "tool_call")
        .expect("the open call ends");
    assert_eq!(ended_call["node"]["status"], "failed");
    let subagent = of_type(&events, "subagent.updated");
    assert_eq!(subagent.last().unwrap()["subagent"]["status"], "failed");
}

#[test]
fn subagent_thread_titles_are_short() {
    use super::subagents::subagent_thread_title;
    assert_eq!(
        subagent_thread_title("Parent", Some("  "), " ", 2),
        "Parent subagent 2"
    );
    assert_eq!(
        subagent_thread_title("Parent", None, " Prompt ", 1),
        "Prompt"
    );
    let long = "x".repeat(80);
    let title = subagent_thread_title("Parent", Some(&long), "", 1);
    assert_eq!(title, format!("{}...", "x".repeat(69)));
    // A surrogate pair at the cut is not split.
    let emoji = format!("{}😀{}", "y".repeat(68), "z".repeat(10));
    assert_eq!(
        subagent_thread_title("Parent", Some(&emoji), "", 1),
        format!("{}...", "y".repeat(68))
    );
}

// ---------------------------------------------------------------------------------------------
// Compaction and wakes
// ---------------------------------------------------------------------------------------------

fn compaction_items(events: &[Value]) -> Vec<Value> {
    events
        .iter()
        .filter(|event| {
            event["type"] == "turn_item.updated" && event["turnItem"]["type"] == "compaction"
        })
        .map(|event| event["turnItem"].clone())
        .collect()
}

fn compacting(uuid: &str) -> Value {
    json!({ "type": "system", "subtype": "status", "status": "compacting", "uuid": uuid })
}

#[test]
fn a_failed_compaction_reports_claudes_error() {
    let mut runtime = started(1);
    runtime.take_events();
    runtime.handle_message(&compacting("c-1"));
    // A second compacting status while it runs changes nothing.
    runtime.handle_message(&compacting("c-2"));
    runtime.handle_message(&json!({
        "type": "system", "subtype": "status", "status": null,
        "compact_result": "failed", "compact_error": "Conversation too long", "uuid": "c-3"
    }));
    let items = compaction_items(&event_values(&mut runtime));
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["status"], "running");
    assert_eq!(items[0]["title"], "Compacting context");
    assert_eq!(items[1]["id"], items[0]["id"]);
    assert_eq!(items[1]["status"], "failed");
    assert_eq!(items[1]["title"], "Context compaction failed");
    assert_eq!(items[1]["summary"], "Conversation too long");
    // The turn ends without reporting it again.
    runtime.handle_message(&result_frame("r-1", &[], 1));
    assert!(compaction_items(&event_values(&mut runtime)).is_empty());
}

#[test]
fn a_boundary_completes_the_compaction_with_its_token_counts() {
    let mut runtime = started(1);
    runtime.take_events();
    runtime.handle_message(&compacting("c-1"));
    runtime.handle_message(&json!({
        "type": "system", "subtype": "compact_boundary", "uuid": "b-1",
        "compact_metadata": { "trigger": "manual", "pre_tokens": 27445, "post_tokens": 1192.4 }
    }));
    let events = event_values(&mut runtime);
    let items = compaction_items(&events);
    assert_eq!(items.len(), 2);
    // The boundary completes the item the status opened.
    assert_eq!(items[1]["nativeItemRef"]["nativeId"], "c-1");
    assert_eq!(items[1]["status"], "completed");
    assert_eq!(items[1]["beforeTokenCount"], 27445);
    assert_eq!(items[1]["afterTokenCount"], 1192);
    let usage = events
        .iter()
        .find(|event| event["type"] == "provider_turn.updated")
        .expect("the context usage after compaction");
    assert_eq!(usage["providerTurn"]["tokenUsage"]["usedTokens"], 1192);
}

#[test]
fn a_compaction_still_running_stops_with_an_interrupted_turn() {
    let mut runtime = started(1);
    runtime.take_events();
    runtime.handle_message(&compacting("c-1"));
    let turn = turn_input(1);
    runtime
        .interrupt_turn(&json!({
            "providerThread": turn["providerThread"],
            "providerTurnId": runtime.active_provider_turn_id().unwrap(),
        }))
        .unwrap();
    runtime.query_exited(ClaudeQueryExit::default());
    let items = compaction_items(&event_values(&mut runtime));
    assert_eq!(items.last().unwrap()["status"], "interrupted");
    assert_eq!(items.last().unwrap()["title"], "Context compaction stopped");
}

#[test]
fn the_compact_commands_synthetic_reply_is_not_shown() {
    let mut runtime = runtime();
    runtime.open_query("native-1", Some("default"));
    let mut input = turn_input(1);
    input["message"]["text"] = json!("/compact");
    runtime
        .start_turn(ClaudeTurnStart {
            input,
            prompt: ClaudePromptReservation::plain_text("/compact"),
            session_title_renamed: None,
            query_policy: ClaudeTurnQueryPolicy::default(),
            prompt_uuid: None,
        })
        .unwrap();
    let mut reply = root_text("a-1", "Not enough messages to compact.");
    reply["local_command_source"] = json!("compact");
    runtime.handle_message(&reply);
    assert!(assistant_texts(&event_values(&mut runtime)).is_empty());
}

#[test]
fn an_idle_peer_turn_asks_for_a_continuation_that_replays_it() {
    let mut runtime = started(1);
    runtime.handle_message(&result_frame("r-1", &[], 1));
    assert_eq!(runtime.active_provider_turn_id(), None);
    runtime.take_events();
    // A peer turn runs while no turn of ours is active.
    runtime.handle_message(
        &json!({ "type": "system", "subtype": "init", "uuid": "init-2", "session_id": "native-1" }),
    );
    // The root init proves a wake began: the runtime asks for its continuation.
    let requests = runtime.take_continuation_requests();
    assert_eq!(
        requests,
        vec![ClaudeContinuationRequest {
            thread_id: "thread:1".to_owned(),
            provider_thread_id: "provider-thread:1".to_owned(),
            detail: None,
            notification: None,
            native_thread_id: "native-1".to_owned(),
            token: requests[0].token,
        }]
    );
    runtime.handle_message(&root_text("a-2", "PEER_ACK"));
    let mut peer_result = result_frame("r-2", &[], 1);
    peer_result["origin"] = json!({ "kind": "peer" });
    runtime.handle_message(&peer_result);
    assert!(event_values(&mut runtime).is_empty());
    // One request per wake.
    runtime.handle_message(
        &json!({ "type": "rate_limit_event", "rate_limit_info": { "status": "allowed" } }),
    );
    assert!(runtime.take_continuation_requests().is_empty());
    let mut input = turn_input(2);
    input["message"] = json!({
        "text": "Background task completed.", "attachments": [],
        "createdBy": "agent", "creationSource": "provider"
    });
    runtime
        .start_turn(ClaudeTurnStart {
            input,
            prompt: ClaudePromptReservation::plain_text(""),
            session_title_renamed: None,
            query_policy: ClaudeTurnQueryPolicy::default(),
            prompt_uuid: None,
        })
        .unwrap();
    let events = event_values(&mut runtime);
    assert_eq!(assistant_texts(&events), vec!["PEER_ACK".to_owned()]);
    let terminal = events
        .iter()
        .find(|event| event["type"] == "turn.terminal")
        .expect("the continuation settles with the buffered result");
    assert_eq!(terminal["status"], "completed");
    assert_eq!(runtime.active_provider_turn_id(), None);
}

#[test]
fn an_empty_continuation_completes_at_once() {
    let mut runtime = started(1);
    runtime.handle_message(&result_frame("r-1", &[], 1));
    runtime.take_events();
    let mut input = turn_input(2);
    input["message"]["createdBy"] = json!("agent");
    input["message"]["creationSource"] = json!("provider");
    runtime
        .start_turn(ClaudeTurnStart {
            input,
            prompt: ClaudePromptReservation::plain_text(""),
            session_title_renamed: None,
            query_policy: ClaudeTurnQueryPolicy::default(),
            prompt_uuid: None,
        })
        .unwrap();
    let events = event_values(&mut runtime);
    assert!(types_of(&events).contains(&"turn.terminal".to_owned()));
    assert_eq!(runtime.active_provider_turn_id(), None);
}

#[test]
fn a_blocked_rate_limit_is_announced_once() {
    let mut runtime = started(1);
    runtime.take_events();
    // TestHost time is a few milliseconds after 1970; the limit resets 90 minutes later.
    let blocked = json!({ "type": "rate_limit_event", "rate_limit_info": {
        "status": "rejected", "rateLimitType": "five_hour", "resetsAt": 5400
    } });
    runtime.handle_message(&blocked);
    runtime.handle_message(&blocked);
    let notices: Vec<Value> = event_values(&mut runtime)
        .into_iter()
        .filter(|event| event["turnItem"]["type"] == "system_notice")
        .map(|event| event["turnItem"].clone())
        .collect();
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0]["message"],
        "Claude usage limit reached. This turn is paused until the 5-hour limit resets in 1h 30m."
    );
    assert_eq!(notices[0]["nativeItemRef"]["strength"], "weak");
    assert!(
        notices[0]["nativeItemRef"]["nativeId"]
            .as_str()
            .unwrap()
            .ends_with(":five_hour:5400")
    );
}

#[test]
fn usage_limit_waits_beyond_a_month_are_not_counted_down() {
    let info = json!({ "status": "rejected", "resetsAt": 40.0 * 24.0 * 3600.0 });
    assert_eq!(
        describe_claude_usage_limit(&info, 0, None),
        "Claude usage limit reached. This turn is paused until the limit resets."
    );
    let info = json!({ "rateLimitType": "seven_day_overage_included", "resetsAt": 120 });
    assert_eq!(
        describe_claude_usage_limit(&info, 0, Some("Opus")),
        "Claude usage limit reached. This turn is paused until the 7-day Opus limit resets in 2m."
    );
}

// `ClaudeAdapterV2.test.ts` 1028 "dates cache expiry from the request start, not the response end"
// and 1043 "counts missing, negative, or non-finite usage fields as zero"
#[test]
fn context_usage_dates_the_cache_and_skips_bad_counts() {
    let requested_at = 1_787_961_600_000;
    let usage = claude_provider_turn_token_usage(
        &json!({
            "input_tokens": 1,
            "output_tokens": 1,
            "cache_creation": { "ephemeral_1h_input_tokens": 0, "ephemeral_5m_input_tokens": 300 },
        }),
        None,
        &iso(requested_at + 180_000),
        "",
        Some(requested_at),
    );
    assert_eq!(usage["promptCacheExpiresAt"], iso(requested_at + 300_000));

    let updated_at = "2026-08-29T00:03:00.000Z";
    let partial = claude_provider_turn_token_usage(
        // JSON has no NaN; a null count is as unusable.
        &json!({
            "input_tokens": 1_200,
            "cache_creation_input_tokens": null,
            "cache_read_input_tokens": -5,
        }),
        Some(200_000),
        updated_at,
        "",
        None,
    );
    assert_eq!(
        partial,
        json!({
            "usedTokens": 1_200,
            "maxTokens": 200_000,
            "inputTokens": 1_200,
            "cachedInputTokens": 0,
            "outputTokens": 0,
            "reasoningOutputTokens": 0,
            "updatedAt": updated_at,
        })
    );
}
