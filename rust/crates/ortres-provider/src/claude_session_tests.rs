use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use pretty_assertions::assert_eq;
use serde_json::{Map, Value, json};

use super::*;
use crate::claude_requests::{
    ClaudeApprovalCallbackOptions, PermissionResultInput, ProviderApprovalDecision,
    claude_approval_presentation, permission_result_from_decision,
};
use crate::claude_result::{ClaudeTerminalStatus, terminal_status_from_result};

// ---------------------------------------------------------------------------------------------
// A scripted fake CLI: each line the client writes may queue stdout lines.
// ---------------------------------------------------------------------------------------------

type Script = Box<dyn FnMut(&Value) -> Vec<Value> + Send>;

struct FakeCli {
    stdout: VecDeque<String>,
    written: Arc<Mutex<Vec<Value>>>,
    script: Script,
    exit: ClaudeExitReport,
    stderr: String,
    answered: bool,
}

impl FakeCli {
    fn new(script: impl FnMut(&Value) -> Vec<Value> + Send + 'static) -> Self {
        Self {
            stdout: VecDeque::new(),
            written: Arc::new(Mutex::new(Vec::new())),
            script: Box::new(script),
            exit: ClaudeExitReport {
                code: Some(0),
                signal: None,
                stderr_tail: String::new(),
            },
            stderr: String::new(),
            answered: false,
        }
    }

    fn exits(mut self, code: Option<i32>, signal: Option<&str>, stderr: &str) -> Self {
        self.exit.code = code;
        self.exit.signal = signal.map(str::to_owned);
        self.stderr = stderr.to_owned();
        self
    }

    fn stdout(mut self, lines: &[Value]) -> Self {
        self.stdout.extend(lines.iter().map(Value::to_string));
        self
    }
}

impl ClaudeTransport for FakeCli {
    fn write_line<'a>(&'a mut self, line: &'a str) -> TransportFuture<'a, ()> {
        Box::pin(async move {
            let frame: Value = serde_json::from_str(line).unwrap();
            self.written.lock().unwrap().push(frame.clone());
            let lines = (self.script)(&frame);
            self.stdout.extend(lines.iter().map(Value::to_string));
            Ok(())
        })
    }

    fn next_line(&mut self) -> TransportFuture<'_, Option<String>> {
        Box::pin(async move { Ok(self.stdout.pop_front()) })
    }

    fn exit_report(&mut self) -> TransportFuture<'_, ClaudeExitReport> {
        Box::pin(async move {
            let mut report = self.exit.clone();
            // P66 stops keeping stderr once the CLI answered.
            report.stderr_tail = if self.answered {
                String::new()
            } else {
                self.stderr.clone()
            };
            Ok(report)
        })
    }

    fn mark_answered(&mut self) {
        self.answered = true;
    }
}

fn control_success(request: &Value, response: Value) -> Value {
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request["request_id"],
            "response": response,
        }
    })
}

fn is_control(frame: &Value, subtype: &str) -> bool {
    frame["type"] == "control_request" && frame["request"]["subtype"] == subtype
}

fn system_init() -> Value {
    json!({ "type": "system", "subtype": "init", "session_id": "s1", "model": "claude-sonnet-4-6" })
}

fn result_success(text: &str) -> Value {
    json!({
        "type": "result", "subtype": "success", "is_error": false, "num_turns": 1,
        "result": text, "stop_reason": "end_turn", "session_id": "s1",
    })
}

async fn drain(
    session: &mut ClaudeSession<FakeCli>,
) -> (Vec<ClaudeInbound>, Result<(), ClaudeSessionError>) {
    let mut seen = Vec::new();
    loop {
        match session.next().await {
            Ok(Some(inbound)) => seen.push(inbound),
            Ok(None) => return (seen, Ok(())),
            Err(error) => return (seen, Err(error)),
        }
    }
}

fn messages(seen: &[ClaudeInbound]) -> Vec<Value> {
    seen.iter()
        .filter_map(|inbound| match inbound {
            ClaudeInbound::Message(message) => Some(message.clone()),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------------------------

#[test]
fn claude_session_control_requests_match_the_sdk_frames() {
    let mut channel = ClaudeControlChannel::new();
    let mut fields = Map::new();
    fields.insert("promptSuggestions".to_owned(), json!(false));
    fields.insert("title".to_owned(), json!("T"));
    let (id, line) = channel.initialize_request(fields).unwrap();
    assert_eq!(id.len(), 13);
    assert_eq!(
        line,
        format!(
            r#"{{"request_id":"{id}","type":"control_request","request":{{"subtype":"initialize","promptSuggestions":false,"title":"T"}}}}"#
        )
    );
    let (id, line) = channel.interrupt_request(false).unwrap();
    assert_eq!(
        line,
        format!(
            r#"{{"request_id":"{id}","type":"control_request","request":{{"subtype":"interrupt"}}}}"#
        )
    );
    let (_, line) = channel.interrupt_request(true).unwrap();
    assert!(line.ends_with(r#""request":{"subtype":"interrupt","cancel_queued":true}}"#));
}

#[test]
fn claude_session_user_prompt_matches_the_replay_prompt_offer() {
    // claude_result_is_error/claude_transcript.ndjson, `prompt.offer:1`.
    assert_eq!(
        user_prompt_message(json!("Say hello before the credentials expire.")).to_string(),
        r#"{"type":"user","message":{"role":"user","content":"Say hello before the credentials expire."},"parent_tool_use_id":null}"#
    );
}

#[test]
fn claude_session_control_responses_resolve_only_pending_requests() {
    let mut channel = ClaudeControlChannel::new();
    let (id, _) = channel.interrupt_request(false).unwrap();
    let unmatched = json!({ "type": "control_response", "response": { "subtype": "success", "request_id": "other", "response": {} } });
    assert_eq!(
        channel.handle_line(&unmatched.to_string()).unwrap(),
        ClaudeLineOutcome::default()
    );
    let error = json!({ "type": "control_response", "response": { "subtype": "error", "request_id": id, "error": "nope" } });
    assert_eq!(
        channel.handle_line(&error.to_string()).unwrap().inbound,
        Some(ClaudeInbound::ControlResponse {
            request_id: id.clone(),
            subtype: "interrupt".to_owned(),
            result: Err("nope".to_owned()),
        })
    );
    // Answered once.
    assert_eq!(
        channel.handle_line(&error.to_string()).unwrap().inbound,
        None
    );
}

#[test]
fn claude_session_skips_blank_non_json_and_sdk_internal_lines() {
    let mut channel = ClaudeControlChannel::new();
    for line in [
        "",
        "   ",
        "not json",
        r#"{"type":"keep_alive"}"#,
        r#"{"type":"transcript_mirror","filePath":"x","entries":[]}"#,
    ] {
        assert_eq!(
            channel.handle_line(line).unwrap(),
            ClaudeLineOutcome::default()
        );
    }
    let init = system_init();
    assert_eq!(
        channel.handle_line(&init.to_string()).unwrap().inbound,
        Some(ClaudeInbound::Message(init))
    );
}

#[test]
fn claude_session_answers_cli_requests_it_has_no_handler_for_like_the_sdk() {
    let mut channel = ClaudeControlChannel::new();
    let request = |id: &str, request: Value| {
        json!({ "type": "control_request", "request_id": id, "request": request }).to_string()
    };
    let replies = |outcome: ClaudeLineOutcome| -> Vec<Value> {
        assert_eq!(outcome.inbound, None);
        outcome
            .replies
            .iter()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    };
    assert_eq!(
        replies(
            channel
                .handle_line(&request(
                    "e1",
                    json!({ "subtype": "elicitation", "mcp_server_name": "m", "message": "?" })
                ))
                .unwrap()
        ),
        vec![
            json!({ "type": "control_response", "response": { "subtype": "success", "request_id": "e1", "response": { "action": "decline" } } })
        ]
    );
    assert_eq!(
        replies(
            channel
                .handle_line(&request(
                    "m1",
                    json!({ "subtype": "mcp_message", "server_name": "t3-code", "message": {} })
                ))
                .unwrap()
        ),
        vec![
            json!({ "type": "control_response", "response": { "subtype": "error", "request_id": "m1", "error": "SDK MCP server not found: t3-code" } })
        ]
    );
    assert_eq!(
        replies(
            channel
                .handle_line(&request(
                    "h1",
                    json!({ "subtype": "hook_callback", "callback_id": "hook_0" })
                ))
                .unwrap()
        ),
        vec![
            json!({ "type": "control_response", "response": { "subtype": "error", "request_id": "h1", "error": "No hook callback found for ID: hook_0" } })
        ]
    );
    assert_eq!(
        replies(
            channel
                .handle_line(&request("u1", json!({ "subtype": "ui_copy" })))
                .unwrap()
        ),
        vec![
            json!({ "type": "control_response", "response": { "subtype": "error", "request_id": "u1", "error": "Unsupported control request subtype: ui_copy" } })
        ]
    );
    for silent in ["remote_tool_call", "request_user_dialog"] {
        assert_eq!(
            channel
                .handle_line(&request("r1", json!({ "subtype": silent })))
                .unwrap(),
            ClaudeLineOutcome::default()
        );
    }
}

#[test]
fn claude_session_can_use_tool_duplicates_and_cancels() {
    let mut channel = ClaudeControlChannel::new();
    let line = json!({
        "type": "control_request",
        "request_id": "p1",
        "request": {
            "subtype": "can_use_tool",
            "tool_name": "Bash",
            "input": { "command": "ls" },
            "tool_use_id": "toolu_1",
            "permission_suggestions": [{ "type": "addRules" }],
            "decision_reason": "ask rule",
            "matched_ask_rule": null,
        }
    })
    .to_string();
    let Some(ClaudeInbound::ToolPermission(request)) = channel.handle_line(&line).unwrap().inbound
    else {
        panic!("expected a permission request");
    };
    assert_eq!(request.tool_name, "Bash");
    assert_eq!(request.tool_use_id.as_deref(), Some("toolu_1"));
    assert_eq!(
        request.suggestions,
        Some(vec![json!({ "type": "addRules" })])
    );
    assert_eq!(request.decision_reason.as_deref(), Some("ask rule"));
    assert_eq!(request.matched_ask_rule, None);
    // A duplicate delivery while in flight is skipped.
    assert_eq!(
        channel.handle_line(&line).unwrap(),
        ClaudeLineOutcome::default()
    );
    let cancel = r#"{"type":"control_cancel_request","request_id":"p1"}"#;
    assert_eq!(
        channel.handle_line(cancel).unwrap().inbound,
        Some(ClaudeInbound::RequestCancelled {
            request_id: "p1".to_owned()
        })
    );
    assert!(!channel.is_in_flight("p1"));
    assert_eq!(channel.handle_line(cancel).unwrap().inbound, None);
}

// ---------------------------------------------------------------------------------------------
// Sessions over the fake CLI
// ---------------------------------------------------------------------------------------------

fn initialize_ok(frame: &Value) -> Vec<Value> {
    if is_control(frame, "initialize") {
        vec![control_success(
            frame,
            json!({ "commands": [], "models": [] }),
        )]
    } else {
        Vec::new()
    }
}

#[tokio::test]
async fn claude_session_initialize_keeps_messages_read_before_the_answer() {
    let cli = FakeCli::new(|frame| {
        if is_control(frame, "initialize") {
            vec![
                json!({ "type": "keep_alive" }),
                system_init(),
                control_success(frame, json!({ "commands": ["/goal"] })),
            ]
        } else {
            Vec::new()
        }
    });
    let mut session = ClaudeSession::new(cli);
    let response = session.initialize(Map::new()).await.unwrap();
    assert_eq!(response, json!({ "commands": ["/goal"] }));
    let (seen, end) = drain(&mut session).await;
    assert!(end.is_ok());
    assert_eq!(messages(&seen), vec![system_init()]);
}

#[tokio::test]
async fn claude_session_initialize_error_and_silent_exit() {
    let cli = FakeCli::new(|frame| {
        vec![
            json!({ "type": "control_response", "response": { "subtype": "error", "request_id": frame["request_id"], "error": "bad init" } }),
        ]
    });
    let mut session = ClaudeSession::new(cli);
    assert!(matches!(
        session.initialize(Map::new()).await,
        Err(ClaudeSessionError::ControlRequest(message)) if message == "bad init"
    ));

    let mut session = ClaudeSession::new(FakeCli::new(|_| Vec::new()));
    assert!(matches!(
        session.initialize(Map::new()).await,
        Err(ClaudeSessionError::NoControlResponse(subtype)) if subtype == "initialize"
    ));
}

/// Test 2: a `can_use_tool` request carries what the P58 presentation needs; answering
/// `acceptForSession` writes the P58 permission result back and the turn completes.
#[tokio::test]
async fn claude_session_approval_round_trip() {
    let cli = FakeCli::new(|frame| {
        if is_control(frame, "initialize") {
            return initialize_ok(frame);
        }
        if frame["type"] == "user" {
            return vec![
                system_init(),
                json!({ "type": "assistant", "parent_tool_use_id": null, "message": { "role": "assistant", "content": [
                    { "type": "tool_use", "id": "toolu_1", "name": "Bash", "input": { "command": "rm -rf build" } }
                ] } }),
                json!({ "type": "control_request", "request_id": "perm-1", "request": {
                    "subtype": "can_use_tool",
                    "tool_name": "Bash",
                    "input": { "command": "rm -rf build" },
                    "tool_use_id": "toolu_1",
                    "decision_reason": "  Needs approval  ",
                    "permission_suggestions": [
                        { "type": "addRules", "rules": [{ "toolName": "Bash", "ruleContent": "rm -rf build" }], "behavior": "allow", "destination": "localSettings" }
                    ],
                } }),
            ];
        }
        if frame["type"] == "control_response" && frame["response"]["request_id"] == "perm-1" {
            return vec![
                json!({ "type": "user", "parent_tool_use_id": null, "message": { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": "toolu_1", "content": "" }
                ] } }),
                json!({ "type": "assistant", "parent_tool_use_id": null, "message": { "role": "assistant", "content": [{ "type": "text", "text": "Done" }] } }),
                result_success("Done"),
            ];
        }
        Vec::new()
    });
    let written = cli.written.clone();
    let mut session = ClaudeSession::new(cli);
    session.initialize(Map::new()).await.unwrap();
    session.send_prompt(json!("clean the build")).await.unwrap();

    let mut request = None;
    while let Some(inbound) = session.next().await.unwrap() {
        if let ClaudeInbound::ToolPermission(found) = inbound {
            request = Some(found);
            break;
        }
    }
    let request = request.unwrap();
    let presentation = claude_approval_presentation(
        "default",
        "rm -rf build",
        &ClaudeApprovalCallbackOptions {
            decision_reason: request.decision_reason.as_deref(),
            matched_ask_rule: request.matched_ask_rule.as_ref(),
            suppress_always_allow_rule: request.suppress_always_allow_rule,
        },
    );
    assert_eq!(
        Value::Object(presentation),
        json!({ "reason": "Needs approval" })
    );

    let tool_input = request.input.as_object().unwrap().clone();
    let result = permission_result_from_decision(&PermissionResultInput {
        tool_name: &request.tool_name,
        decision: ProviderApprovalDecision::AcceptForSession,
        tool_input: &tool_input,
        tool_use_id: request.tool_use_id.as_deref().unwrap(),
        suggestions: request.suggestions.as_deref(),
        feedback: None,
        managed_ceiling: None,
    });
    assert!(
        session
            .answer_permission(&request, result.clone())
            .await
            .unwrap()
    );
    // Answered once only.
    assert!(
        !session
            .answer_permission(&request, result.clone())
            .await
            .unwrap()
    );

    let (seen, end) = drain(&mut session).await;
    assert!(end.is_ok());
    let last = messages(&seen).pop().unwrap();
    assert_eq!(
        terminal_status_from_result(&last, None),
        ClaudeTerminalStatus::Completed
    );

    let written = written.lock().unwrap().clone();
    let reply = written
        .iter()
        .find(|frame| frame["type"] == "control_response")
        .unwrap();
    assert_eq!(
        reply,
        &json!({ "type": "control_response", "response": {
            "subtype": "success",
            "request_id": "perm-1",
            "response": result,
        } })
    );
    assert_eq!(reply["response"]["response"]["behavior"], "allow");
    assert_eq!(
        reply["response"]["response"]["decisionClassification"],
        "user_permanent"
    );
    assert_eq!(reply["response"]["response"]["toolUseID"], "toolu_1");
}

/// Test 3 (protocol half): an interrupt during a running tool sends the SDK interrupt control
/// request and reads its answer. Settling the turn as `interrupted` is adapter state (not ported).
#[tokio::test]
async fn claude_session_interrupt_during_a_tool() {
    let cli = FakeCli::new(|frame| {
        if is_control(frame, "initialize") {
            return initialize_ok(frame);
        }
        if frame["type"] == "user" {
            return vec![
                system_init(),
                json!({ "type": "assistant", "parent_tool_use_id": null, "message": { "role": "assistant", "content": [
                    { "type": "tool_use", "id": "toolu_9", "name": "Bash", "input": { "command": "sleep 60" } }
                ] } }),
            ];
        }
        if is_control(frame, "interrupt") {
            // turn_interrupt_mid_tool: after `query.interrupt` the CLI sends no result; the
            // adapter settles the turn as interrupted itself.
            return vec![control_success(frame, json!({}))];
        }
        Vec::new()
    });
    let written = cli.written.clone();
    let mut session = ClaudeSession::new(cli);
    session.initialize(Map::new()).await.unwrap();
    session.send_prompt(json!("sleep")).await.unwrap();
    // Read up to the running tool.
    loop {
        if let Some(ClaudeInbound::Message(message)) = session.next().await.unwrap()
            && message["type"] == "assistant"
        {
            break;
        }
    }
    let interrupt_id = session.interrupt(false).await.unwrap();
    let (seen, end) = drain(&mut session).await;
    assert!(end.is_ok());
    assert!(seen.iter().any(|inbound| matches!(
        inbound,
        ClaudeInbound::ControlResponse { request_id, subtype, result: Ok(_) }
            if *request_id == interrupt_id && subtype == "interrupt"
    )));
    let written = written.lock().unwrap().clone();
    assert!(written.iter().any(|frame| frame
        == &json!({ "request_id": interrupt_id, "type": "control_request", "request": { "subtype": "interrupt" } })));
}

/// Test 4: the CLI crashes mid-turn. The stream ends with the SDK exit error; its turn failure
/// is `claudeProcessExitFailure`'s.
#[tokio::test]
async fn claude_session_cli_crash_mid_turn() {
    let cli = FakeCli::new(|frame| {
        if is_control(frame, "initialize") {
            return initialize_ok(frame);
        }
        if frame["type"] == "user" {
            return vec![
                system_init(),
                json!({ "type": "assistant", "parent_tool_use_id": null, "message": { "role": "assistant", "content": [{ "type": "text", "text": "Working" }] } }),
            ];
        }
        Vec::new()
    })
    .exits(Some(1), None, "fatal: out of cheese\n");
    let mut session = ClaudeSession::new(cli);
    session.initialize(Map::new()).await.unwrap();
    session.send_prompt(json!("go")).await.unwrap();
    let (seen, end) = drain(&mut session).await;
    assert_eq!(messages(&seen).len(), 2);
    let error = end.unwrap_err();
    // Answered: P66 kept no stderr, as the TS adapter keeps none for turn failures.
    assert_eq!(error.to_string(), "Claude Code process exited with code 1");
    assert_eq!(
        error.process_exit_failure(),
        Some((
            "Claude Code process exited with code 1.".to_owned(),
            "process_exited_nonzero"
        ))
    );
}

#[tokio::test]
async fn claude_session_startup_exits_are_classified_like_the_ts_adapter() {
    async fn startup(cli: FakeCli) -> ClaudeSessionError {
        let mut session = ClaudeSession::new(cli);
        session.send_prompt(json!("hi")).await.unwrap();
        drain(&mut session).await.1.unwrap_err()
    }

    let error = startup(FakeCli::new(|_| Vec::new()).exits(
        Some(1),
        None,
        "Error: --dangerously-skip-permissions cannot be used with root/sudo privileges for security reasons\n",
    ))
    .await;
    assert!(matches!(error, ClaudeSessionError::RootRefusal));

    let error = startup(FakeCli::new(|_| Vec::new()).exits(
        Some(1),
        None,
        "No conversation found with session ID: abc\n",
    ))
    .await;
    assert!(matches!(error, ClaudeSessionError::ConversationNotFound));

    let error = startup(FakeCli::new(|_| Vec::new()).exits(Some(2), None, "boom\n")).await;
    assert_eq!(
        error.to_string(),
        format!(
            "Claude Code process exited with code 2 before it started. {}",
            provider_process_exit_guidance(Some(&json!("boom\n")))
        )
    );

    let error = startup(FakeCli::new(|_| Vec::new()).exits(None, Some("SIGKILL"), "")).await;
    assert!(matches!(
        error,
        ClaudeSessionError::StartupExit { status, .. }
            if status == "Claude Code process terminated by signal SIGKILL"
    ));

    // A clean exit before any message is the end of the stream.
    let mut session = ClaudeSession::new(FakeCli::new(|_| Vec::new()));
    assert!(drain(&mut session).await.1.is_ok());
}

#[tokio::test]
async fn claude_session_resume_of_a_missing_conversation_after_it_answered() {
    let cli = FakeCli::new(|_| Vec::new())
        .stdout(&[json!({
            "type": "result", "subtype": "error_during_execution", "is_error": true, "num_turns": 0,
            "errors": ["No conversation found with session ID: 7901ee61"], "session_id": "s1",
        })])
        .exits(Some(1), None, "");
    let mut session = ClaudeSession::new(cli);
    let (_, end) = drain(&mut session).await;
    assert!(matches!(end, Err(ClaudeSessionError::ConversationNotFound)));
}

#[tokio::test]
async fn claude_session_exit_after_an_error_result_reports_the_result_text() {
    let cli = FakeCli::new(|_| Vec::new())
        .stdout(&[
            system_init(),
            json!({
                "type": "result", "subtype": "success", "is_error": true, "num_turns": 1,
                "result": "Failed to authenticate. API Error: 401", "session_id": "s1",
            }),
        ])
        .exits(Some(1), None, "");
    let mut session = ClaudeSession::new(cli);
    let (_, end) = drain(&mut session).await;
    let error = end.unwrap_err();
    assert_eq!(
        error.to_string(),
        "Claude Code returned an error result: Failed to authenticate. API Error: 401"
    );
    assert_eq!(error.process_exit_failure(), None);

    // A later SDK message clears it.
    let cli = FakeCli::new(|_| Vec::new())
        .stdout(&[
            json!({ "type": "result", "subtype": "error_max_turns", "is_error": true, "num_turns": 1, "errors": [" a ", "", "b"] }),
            json!({ "type": "assistant", "parent_tool_use_id": null, "message": { "content": [] } }),
        ])
        .exits(None, Some("SIGTERM"), "");
    let mut session = ClaudeSession::new(cli);
    let error = drain(&mut session).await.1.unwrap_err();
    assert_eq!(
        error.process_exit_failure(),
        Some((
            "Claude Code process terminated by signal SIGTERM.".to_owned(),
            "process_killed_by_signal"
        ))
    );

    // The joined `errors` of a non-success result.
    let mut memory = ErrorResultMemory::default();
    memory.observe(&json!({ "type": "result", "subtype": "error_max_turns", "is_error": true, "num_turns": 1, "errors": [" a ", "", "b"] }));
    assert_eq!(memory.last_error_text.as_deref(), Some("a; b"));
}

#[test]
fn claude_session_signal_names_follow_the_sdk_check() {
    assert!(is_signal_name("SIGKILL"));
    assert!(is_signal_name("SIG34"));
    assert!(!is_signal_name("SIGTOOLONGNAME"));
    assert!(!is_signal_name("KILL"));
    let report = ClaudeExitReport {
        code: None,
        signal: Some("weird".to_owned()),
        stderr_tail: " tail \n".to_owned(),
    };
    assert!(matches!(
        report.sdk_exit_error(),
        Some(ClaudeSessionError::ProcessExit { message, status, .. })
            if message == "Claude Code process terminated by signal weird. stderr: tail"
                && status == "Claude Code process terminated by signal unknown"
    ));
}
