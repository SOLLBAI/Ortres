#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! One test per branch of what `apply_kiro_agent` reads from Kiro's notifications. The shapes are
//! the ones in `apps/server/src/orchestration-v2/testkit/fixtures/kiro_*`.

use pretty_assertions::assert_eq;

use super::*;
use crate::provider_failure_text::DEFAULT_PROVIDER_FAILURE_MESSAGE;

fn notification(session_id: &str, update: Value) -> Value {
    json!({ "sessionId": session_id, "update": update })
}

fn info(kiro: Value) -> Value {
    json!({ "sessionUpdate": "session_info_update", "_meta": { "kiro": kiro } })
}

#[test]
fn drops_the_cloud_config_call_until_it_ends() {
    let ignore = make_kiro_cloud_config_filter();
    let call = |kind: &str, status: &str, tool_id: Option<&str>| {
        let mut update = json!({ "sessionUpdate": kind, "toolCallId": "config", "status": status });
        if let Some(tool_id) = tool_id {
            update["_meta"] = json!({ "kiro": { "toolId": tool_id } });
        }
        update
    };
    let fetch = call("tool_call", "in_progress", Some("fetch_cloud_config"));
    let progress = call("tool_call_update", "in_progress", None);
    let done = call("tool_call_update", "completed", None);

    assert!(!ignore(&notification("s", progress.clone())));
    assert!(ignore(&notification("s", fetch.clone())));
    assert!(ignore(&notification("s", progress.clone())));
    // The same id in another session, and other updates of this one, pass.
    assert!(!ignore(&notification("other", progress.clone())));
    assert!(!ignore(&notification(
        "s",
        info(json!({ "kind": "turn_start" }))
    )));
    assert!(ignore(&notification("s", done.clone())));
    assert!(!ignore(&notification("s", done)));

    assert!(ignore(&notification("s", fetch)));
    assert!(ignore(&notification(
        "s",
        call("tool_call_update", "failed", None)
    )));
    assert!(!ignore(&notification("s", progress)));
    assert!(!ignore(&notification(
        "s",
        call("tool_call", "in_progress", Some("read_file"))
    )));
}

/// The visible text of each chunk, after a `steering_injected` update.
fn visible_after_steer(chunks: &[&str]) -> Vec<String> {
    let strip = make_kiro_steering_note_filter();
    strip(notification(
        "s",
        info(json!({ "kind": "steering_injected" })),
    ));
    chunks.iter().map(|text| shown(&strip, "s", text)).collect()
}

fn shown(strip: &impl Fn(Value) -> Value, session_id: &str, text: &str) -> String {
    let update = json!({
        "sessionUpdate": "agent_message_chunk",
        "content": { "type": "text", "text": text },
    });
    strip(notification(session_id, update))["update"]["content"]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn drops_the_steering_note_kiro_adds_to_its_reply() {
    assert_eq!(
        visible_after_steer(&["Done.\n\n[STEERING steer-1: applied]"]),
        ["Done."]
    );
    assert_eq!(
        visible_after_steer(&["Done.", "[STEER", "ING steer-1: app", "lied] More"]),
        ["Done.", "", "", " More"]
    );
    // A chunk end that only looked like the note is given back.
    assert_eq!(
        visible_after_steer(&["See [", "1] and [STEER", "s]"]),
        ["See ", "[1] and ", "[STEERs]"]
    );
    assert_eq!(
        visible_after_steer(&["a [STEERING steer-1: x]b [STEERING steer-2: y]"]),
        ["ab"]
    );
}

#[test]
fn strips_notes_only_between_a_steer_and_its_clearing() {
    let strip = make_kiro_steering_note_filter();
    let note = "Hi [STEERING steer-1: x]";
    assert_eq!(shown(&strip, "s", note), note);
    let injected = notification("s", info(json!({ "kind": "steering_injected" })));
    assert_eq!(strip(injected.clone()), injected);
    assert_eq!(shown(&strip, "other", note), note);
    assert_eq!(shown(&strip, "s", note), "Hi");
    strip(notification(
        "s",
        info(json!({ "kind": "steering_cleared" })),
    ));
    assert_eq!(shown(&strip, "s", note), note);
}

#[test]
fn routes_a_sub_agents_frames_to_its_own_session() {
    let framed = |kiro: Value| {
        let update = json!({ "sessionUpdate": "tool_call", "_meta": { "kiro": kiro } });
        normalize_kiro_session_update(notification("parent", update))["sessionId"].clone()
    };
    assert_eq!(framed(json!({ "agentSubtaskId": "child" })), "child");
    assert_eq!(
        framed(json!({ "agentSubtaskId": "child", "kind": "turn_start" })),
        "child"
    );
    // The call that runs the sub-agent stays with the parent.
    assert_eq!(
        framed(json!({ "agentSubtaskId": "child", "kind": "agent-subtask" })),
        "parent"
    );
    assert_eq!(
        framed(json!({ "agentSubtaskId": "child", "kind": 1 })),
        "parent"
    );
    assert_eq!(framed(json!({ "kind": "turn_start" })), "parent");
}

fn subtask_call(status: Option<AcpToolCallStatus>, data: Value) -> AcpToolCallState {
    let mut data = data;
    data["meta"] = json!({ "kiro": { "agentSubtaskId": "child", "kind": "agent-subtask" } });
    AcpToolCallState {
        tool_call_id: "call-1".to_owned(),
        kind: None,
        title: Some("Sub-agent".to_owned()),
        status,
        command: None,
        detail: None,
        data: data.as_object().unwrap().clone(),
    }
}

#[test]
fn projects_the_invoke_sub_agent_call() {
    let input = json!({ "name": "scout", "prompt": "Look around" });
    let tool = subtask_call(
        Some(AcpToolCallStatus::Completed),
        json!({ "rawInput": input, "rawOutput": "Found it" }),
    );
    assert_eq!(
        extract_kiro_subagent_update(&tool),
        Some(AcpAdapterV2SubagentUpdate {
            native_task_id: "call-1".to_owned(),
            prompt: "Look around".to_owned(),
            title: Some("scout".to_owned()),
            model: None,
            status: AcpSubagentUpdateStatus::Completed,
            child_session_id: Some("child".to_owned()),
            result: Some("Found it".to_owned()),
            suppress_normal_tool: false,
        })
    );

    let without_input = |title: Option<&str>| {
        let tool = AcpToolCallState {
            title: title.map(str::to_owned),
            ..subtask_call(
                None,
                json!({ "rawInput": { "name": "scout" }, "rawOutput": {} }),
            )
        };
        let update = extract_kiro_subagent_update(&tool).unwrap();
        assert_eq!((update.title, update.result), (None, None));
        assert_eq!(update.status, AcpSubagentUpdateStatus::Running);
        update.prompt
    };
    assert_eq!(without_input(Some("Sub-agent")), "Sub-agent");
    assert_eq!(without_input(None), "Kiro sub-agent");

    let failed = subtask_call(Some(AcpToolCallStatus::Failed), json!({}));
    assert_eq!(
        extract_kiro_subagent_update(&failed).unwrap().status,
        AcpSubagentUpdateStatus::Failed
    );

    let mut other = subtask_call(None, json!({}));
    other.data["meta"]["kiro"]["kind"] = json!("tool");
    assert_eq!(extract_kiro_subagent_update(&other), None);
    other.data.remove("meta");
    assert_eq!(extract_kiro_subagent_update(&other), None);
}

#[test]
fn takes_only_turn_output_as_the_start_of_a_prompt() {
    for update in [
        json!({ "sessionUpdate": "agent_message_chunk" }),
        json!({ "sessionUpdate": "agent_thought_chunk" }),
        json!({ "sessionUpdate": "tool_call" }),
        json!({ "sessionUpdate": "plan_update" }),
        info(json!({ "kind": "turn_start" })),
    ] {
        assert!(is_kiro_prompt_activity(&update), "{update}");
    }
    for update in [
        json!({ "sessionUpdate": "config_option_update" }),
        json!({ "sessionUpdate": "session_info_update" }),
        info(json!({ "kind": "user_message_id_assigned" })),
    ] {
        assert!(!is_kiro_prompt_activity(&update), "{update}");
    }
}

#[test]
fn shows_kiros_own_message_for_a_request_error_only() {
    let shown = kiro_prompt_failure(&AcpError {
        code: -32000,
        ..AcpError::invalid_params("The model 'x' is not available.")
    });
    assert_eq!(shown.message, "The model 'x' is not available.");
    assert_eq!(shown.code.as_deref(), Some("-32000"));

    let transport = kiro_prompt_failure(&AcpError::transport("socket closed", "exit"));
    assert_eq!(transport.message, DEFAULT_PROVIDER_FAILURE_MESSAGE);
    assert_eq!(transport.code, None);
}
