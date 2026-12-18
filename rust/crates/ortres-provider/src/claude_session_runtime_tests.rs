use std::collections::VecDeque;
use std::path::PathBuf;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;

// ---------------------------------------------------------------------------------------------
// Replays: the TS adapter's event lists (rust/fixtures/claude_session_runtime) for the CLI
// transcripts already in the repo (apps/server/src/orchestration-v2/testkit/fixtures).
// ---------------------------------------------------------------------------------------------

struct TestHost {
    now_ms: i64,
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
}

fn runtime() -> ClaudeSessionRuntime<TestHost> {
    ClaudeSessionRuntime::new(
        TestHost { now_ms: 2 },
        "provider-session:test".to_owned(),
        None,
    )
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
        "apps/server/src/orchestration-v2/testkit/fixtures/{name}/claude_transcript.ndjson"
    )));
    let mut starts: VecDeque<Value> = VecDeque::new();
    let mut interrupts: VecDeque<Value> = VecDeque::new();
    let mut expected = Vec::new();
    for line in &golden {
        match line.get("call").and_then(Value::as_str) {
            Some("startTurn") => starts.push_back(line["input"].clone()),
            Some("interruptTurn") => interrupts.push_back(line["input"].clone()),
            Some(other) => panic!("{name}: unexpected call {other}"),
            None => expected.push(without_times(&line["event"])),
        }
    }

    let session_id = starts[0]["providerThread"]["providerSessionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut runtime = ClaudeSessionRuntime::new(TestHost { now_ms: 2 }, session_id, None);
    let mut closed = false;
    for entry in &transcript {
        let label = entry
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match entry.get("type").and_then(Value::as_str) {
            // A new process: the next prompt opens its query.
            Some("expect_outbound") if label.starts_with("query.open") => closed = false,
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
                    runtime.open_query(&native);
                }
                let title = input["appThread"]["title"].as_str().unwrap_or_default();
                let renamed = runtime
                    .session_title_needs_rename(&native, title)
                    .then_some(true);
                let prompt =
                    ClaudePromptReservation::plain_text(input["message"]["text"].as_str().unwrap());
                runtime
                    .start_turn(ClaudeTurnStart {
                        input,
                        prompt,
                        session_title_renamed: renamed,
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
            Some("emit_inbound") if !closed => runtime.handle_message(&entry["frame"]),
            Some("runtime_exit") if !closed => runtime.query_exited(ClaudeQueryExit::default()),
            _ => {}
        }
    }
    assert!(starts.is_empty(), "{name}: unused startTurn inputs");
    assert!(interrupts.is_empty(), "{name}: unused interruptTurn inputs");
    let actual = runtime
        .take_events()
        .iter()
        .map(|event| without_times(&serde_json::to_value(event).unwrap()))
        .collect();
    (actual, expected)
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
    runtime.open_query("native-1");
    runtime
        .start_turn(ClaudeTurnStart {
            input: turn_input(ordinal),
            prompt: ClaudePromptReservation::plain_text("hi"),
            session_title_renamed: None,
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
        })
        .unwrap_err();
    assert_eq!(error.to_string(), CLAUDE_QUERY_ENDED_BEFORE_TURN_DETAIL);
    assert!(runtime.take_events().is_empty());
}

#[test]
fn a_failed_rename_drops_the_applied_title() {
    let mut runtime = runtime();
    runtime.open_query("native-1");
    let mut input = turn_input(1);
    input["appThread"]["title"] = json!("Renamed");
    assert!(runtime.session_title_needs_rename("native-1", "Renamed"));
    runtime
        .start_turn(ClaudeTurnStart {
            input,
            prompt: ClaudePromptReservation::plain_text("hi"),
            session_title_renamed: Some(false),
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
