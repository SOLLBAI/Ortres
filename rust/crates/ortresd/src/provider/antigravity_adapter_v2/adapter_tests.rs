//! `apps/server/src/orchestration-v2/Adapters/AntigravityAdapterV2.test.ts`: the flavor cases.
//! The rest drive a whole adapter over a scripted agent wire, which this binary cannot reach.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use futures::future::pending;
use pretty_assertions::assert_eq;
use serde_json::Map;

use super::*;

/// The two protocol helpers as the cases below need them.
fn options() -> AntigravityAdapterV2Options {
    AntigravityAdapterV2Options {
        instance_id: "antigravity".to_owned(),
        self_invocation: SelfInvocation {
            command: "t3".to_owned(),
            entrypoint: None,
        },
        make_runtime: Arc::new(|_| pending().boxed()),
        with_process: Arc::new(|_, task| async move { Ok(task.await) }.boxed()),
        default_model: Arc::new(|| async { None }.boxed()),
        supports_native_goals: None,
        on_session_started: None,
        on_session_event: None,
        native_logging: None,
        continuation_requests: None,
        profile_directory: None,
        attachments_dir: "/state/attachments".to_owned(),
        classify_antigravity_subagent_tool_call: Arc::new(|_: &AcpToolCallState| Some("subagent")),
        antigravity_subagent_output: Arc::new(|tool_call: &AcpToolCallState| {
            tool_call
                .data
                .get("rawOutput")
                .and_then(Value::as_str)
                .map(str::to_owned)
        }),
        normalize_antigravity_tool_call: Arc::new(Clone::clone),
        watch_antigravity_prompt_outcome: Arc::new(|_| pending().boxed()),
    }
}

fn tool_call(id: &str, title: &str, status: AcpToolCallStatus, data: Value) -> AcpToolCallState {
    let Value::Object(data) = data else {
        panic!("data is an object");
    };
    AcpToolCallState {
        tool_call_id: id.to_owned(),
        kind: Some("other".to_owned()),
        title: Some(title.to_owned()),
        status: Some(status),
        command: None,
        detail: None,
        data,
    }
}

// AntigravityAdapterV2.test.ts:83
#[test]
fn keeps_a_successful_subagent_launch_running_until_the_parent_turn_becomes_idle() {
    let flavor = make_antigravity_acp_adapter_flavor(options());
    let extract = flavor.extract_subagent_update.as_ref().unwrap();
    let batch = extract(&tool_call(
        "trajectory:4",
        "Running start_subagent",
        AcpToolCallStatus::Completed,
        json!({ "rawOutput": "Started two agents." }),
    ))
    .unwrap();
    assert_eq!(batch.status, AcpSubagentUpdateStatus::Running);
    assert_eq!(batch.prompt, "Started two agents.");
    assert_eq!(batch.result, None);
    assert!(flavor.subagents_idle_on_turn_completion);

    // Permission prompts carry the launch; later updates for the same call do not.
    let launch = extract(&tool_call(
        "35bea692fa95447fbdae6333fec5515f",
        "Run invoke_subagent?",
        AcpToolCallStatus::Pending,
        json!({ "rawInput": { "Subagents": [
            { "TypeName": "research", "Role": "Readme Reader", "Prompt": "Read README.md" },
        ] } }),
    ))
    .unwrap();
    assert_eq!(launch.title.as_deref(), Some("Readme Reader"));
    assert_eq!(launch.prompt, "Read README.md");

    // agy 1.5.x auto-approves one subagent per call with a flat input.
    let single = extract(&tool_call(
        "call_16976942396429577770",
        "Run invoke_subagent",
        AcpToolCallStatus::Completed,
        json!({ "rawInput": {
            "TypeName": "research", "Role": "Codebase Researcher", "Prompt": "Read README.md",
        } }),
    ))
    .unwrap();
    assert_eq!(single.status, AcpSubagentUpdateStatus::Running);
    assert_eq!(single.title.as_deref(), Some("Codebase Researcher"));
    assert_eq!(single.prompt, "Read README.md");
}

fn permission_request(tool_call_id: &str, options: &[(&str, &str)]) -> Value {
    let options: Vec<Value> = options
        .iter()
        .map(|(id, name)| json!({ "optionId": id, "name": name, "kind": "allow_once" }))
        .collect();
    json!({
        "sessionId": "session-1",
        "options": options,
        "toolCall": { "toolCallId": tool_call_id, "title": "Which branch?" },
    })
}

fn answers(id: &str, answer: &str) -> Map<String, Value> {
    Map::from_iter([(id.to_owned(), json!(answer))])
}

fn option_members<'a>(question: &'a Value, key: &str) -> Vec<&'a Value> {
    question["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| &option[key])
        .collect()
}

// AntigravityAdapterV2.test.ts:126
#[test]
fn routes_interaction_permission_requests_to_the_question_card() {
    let flavor = make_antigravity_acp_adapter_flavor(options());
    let extract = flavor.extract_permission_question.as_ref().unwrap();
    let question = extract(&permission_request(
        "interaction_1",
        &[("main", "main"), ("dev", "dev")],
    ))
    .unwrap();
    assert_eq!(option_members(&question.question, "label"), ["main", "dev"]);
    assert_eq!(
        (question.respond)(&answers("interaction_1", "dev")),
        Some(json!({ "outcome": { "outcome": "selected", "optionId": "dev" } }))
    );
    assert_eq!((question.respond)(&answers("interaction_1", "nope")), None);
    assert!(extract(&permission_request("tool_1", &[("allow", "Allow")])).is_none());
}

// AntigravityAdapterV2.test.ts:149
#[test]
fn keeps_the_question_card_to_the_agents_own_options() {
    let flavor = make_antigravity_acp_adapter_flavor(options());
    let extract = flavor.extract_permission_question.as_ref().unwrap();
    let question = extract(&permission_request(
        "interaction_2",
        &[("opt-main", "main"), ("opt-dev", "dev")],
    ))
    .unwrap();
    assert_eq!(question.question["allowCustomAnswer"], false);
    assert_eq!(
        option_members(&question.question, "value"),
        ["opt-main", "opt-dev"]
    );
    assert_eq!(
        (question.respond)(&answers("interaction_2", "opt-dev")),
        Some(json!({ "outcome": { "outcome": "selected", "optionId": "opt-dev" } }))
    );
}

// Lines 80–99 and 248–330 of the source have no case that runs without an adapter.
#[test]
fn maps_modes_both_ways_and_names_its_capabilities() {
    let flavor = make_antigravity_acp_adapter_flavor(options());
    let runtime_mode_of = flavor.runtime_mode_for_session_mode.as_ref().unwrap();
    assert_eq!(runtime_mode_of("yolo"), Some(RuntimeMode::FullAccess));
    assert_eq!(runtime_mode_of("plan"), None);
    let capabilities = antigravity_provider_capabilities_v2();
    assert_eq!(capabilities["tools"]["supportsMcpTools"], true);
    assert_eq!(capabilities["subagents"]["supportsSubagents"], true);
    assert!(flavor.watch_prompt_outcome.is_none());
}
