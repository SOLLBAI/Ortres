//! Events, assistant segments and config options: `AcpJsonRpcConnection.test.ts`.

use pretty_assertions::assert_eq;

use super::*;
use crate::provider_acp::server_adapter::acp_runtime::AcpSetConfigOptionOptions;
use crate::provider_acp::server_adapter::acp_session_runtime_options::AcpResumeMethod;
use crate::provider_options::OptionValue;

const SESSION: &str = "mock-session-1";

/// Starts an agent with this environment, sends one prompt and gives all events up to its end.
async fn events_of_a_prompt(agents: &Agents, env: &[(&str, &str)]) -> Vec<Value> {
    let runtime = agents.make(agents.options(env)).await;
    let events = Events::of(&runtime);
    let started = within(runtime.start()).await.unwrap();
    assert_eq!(started.initialize_result["protocolVersion"], 2);
    assert_eq!(started.session_id, SESSION);
    let answer = prompt(&runtime, "hi").await.unwrap();
    assert_eq!(answer["stopReason"], "end_turn");
    within(runtime.drain_events()).await;
    agents.close(&runtime).await;
    events.all()
}

async fn model(runtime: &AcpSessionRuntime) -> Value {
    let options = within(runtime.get_config_options()).await;
    let model = options.iter().find(|option| option["category"] == "model");
    model.unwrap()["currentValue"].clone()
}

// AcpJsonRpcConnection.test.ts:182, both cases
#[tokio::test]
async fn buffers_root_metadata_while_startup_is_still_pending() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    for setup_method in ["session/new", "session/resume"] {
        let mut options = if setup_method == "session/resume" {
            AcpSessionRuntimeOptions {
                resume_session_id: Some(SESSION.to_owned()),
                resume_method: Some(AcpResumeMethod::Resume),
                ..agents.options(&[("T3_ACP_SESSION_LIFECYCLE", "1")])
            }
        } else {
            agents.options(&[])
        };
        let setup_replied = AcpDeferred::<()>::new();
        let allow_startup = AcpDeferred::<()>::new();
        options.request_logger = Some({
            let (setup_replied, allow_startup) = (setup_replied.clone(), allow_startup.clone());
            Arc::new(move |event| {
                let (setup_replied, allow_startup) = (setup_replied.clone(), allow_startup.clone());
                async move {
                    if event.method == setup_method
                        && event.status == AcpSessionRequestStatus::Succeeded
                    {
                        setup_replied.succeed(());
                        allow_startup.wait().await;
                    }
                }
                .boxed()
            })
        });
        let runtime = agents.make(options).await;
        let events = Events::of(&runtime);
        let startup = tokio::spawn(runtime.start());
        within(setup_replied.wait()).await;
        within(runtime.request("_test/startup-metadata", json!({})))
            .await
            .unwrap();
        allow_startup.succeed(());
        within(startup).await.unwrap().unwrap();
        within(runtime.drain_events()).await;

        let events = events.all();
        assert_eq!(
            tags(&events),
            [
                "AvailableCommandsUpdated",
                "ModeChanged",
                "ConfigOptionsUpdated"
            ],
            "{setup_method}"
        );
        // `normalizeSessionUpdate` adds the input; `toMatchObject` does not look at it.
        assert_eq!(
            events[0]["availableCommands"],
            json!([{ "name": "plan", "description": "Native command", "input": null }])
        );
        let mode = within(runtime.get_mode_state()).await.unwrap();
        assert_eq!(mode.current_mode_id, "code");
        assert_eq!(
            events[2]["configOptions"],
            Value::Array(within(runtime.get_config_options()).await)
        );
        assert_eq!(model(&runtime).await, "gpt-5.4");
        agents.close(&runtime).await;
    }
}

// AcpJsonRpcConnection.test.ts:243
#[tokio::test]
async fn publishes_model_changes_returned_by_a_config_request_and_live_notifications() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let runtime = agents.started(&[]).await;
    let mut updates = runtime.get_events().filter_map(|event| {
        ready(match event {
            AcpSessionRuntimeEvent::Parsed(event) => Some(event.to_json())
                .filter(|event| event["_tag"] == "ConfigOptionsUpdated")
                .map(|mut event| event["configOptions"].take()),
            _ => None,
        })
    });
    let selected = within(runtime.set_config_option(
        "model",
        OptionValue::String("composer-2".to_owned()),
        AcpSetConfigOptionOptions::default(),
    ))
    .await
    .unwrap();
    assert_eq!(
        within(updates.next()).await.as_ref(),
        Some(&selected["configOptions"])
    );
    within(runtime.request("_test/startup-metadata", json!({})))
        .await
        .unwrap();
    assert_eq!(
        within(updates.next()).await,
        Some(Value::Array(within(runtime.get_config_options()).await))
    );
    agents.close(&runtime).await;
}

// AcpJsonRpcConnection.test.ts:784
#[tokio::test]
async fn starts_a_session_prompts_and_emits_normalized_events_against_the_mock_agent() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let events = events_of_a_prompt(&agents, &[]).await;
    assert_eq!(
        tags(&events),
        [
            "PlanUpdated",
            "AssistantItemStarted",
            "ContentDelta",
            "AssistantItemCompleted"
        ]
    );
    let plan = &events[0]["payload"];
    assert_eq!(plan["nativePlanId"], "mock-plan");
    assert_eq!(plan["kind"], "items");
    assert_eq!(plan["plan"].as_array().unwrap().len(), 2);
    assert_eq!(events[2]["itemId"], events[1]["itemId"]);
}

// AcpJsonRpcConnection.test.ts:841
#[tokio::test]
async fn keeps_assistant_item_ids_unique_when_a_provider_session_restarts() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let mut item_ids = Vec::new();
    for _ in 0..2 {
        let events = events_of_a_prompt(&agents, &[]).await;
        assert_eq!(events[1]["_tag"], "AssistantItemStarted");
        item_ids.push(events[1]["itemId"].as_str().unwrap().to_owned());
    }
    assert_ne!(item_ids[0], item_ids[1]);
}

// AcpJsonRpcConnection.test.ts:878
#[tokio::test]
async fn drops_session_updates_emitted_for_a_child_acp_session() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let env = [("T3_ACP_EMIT_FOREIGN_SESSION_UPDATES", "1")];
    let events = events_of_a_prompt(&agents, &env).await;
    assert_eq!(
        tags(&events),
        [
            "AssistantItemStarted",
            "ContentDelta",
            "ContentDelta",
            "AssistantItemCompleted"
        ]
    );
    assert_eq!(events[1]["text"], "root before child");
    assert_eq!(events[2]["text"], " root after child");
}

// AcpJsonRpcConnection.test.ts:922
#[tokio::test]
async fn segments_assistant_text_around_acp_tool_calls() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let env = [("T3_ACP_EMIT_INTERLEAVED_ASSISTANT_TOOL_CALLS", "1")];
    let events = events_of_a_prompt(&agents, &env).await;
    // TypeScript takes the first seven.
    assert_eq!(
        tags(&events),
        [
            "AssistantItemStarted",
            "ContentDelta",
            "AssistantItemCompleted",
            "ToolCallUpdated",
            "ToolCallUpdated",
            "AssistantItemStarted",
            "ContentDelta",
            "AssistantItemCompleted"
        ]
    );
    let item = |index: usize| events[index]["itemId"].as_str().unwrap();
    assert_eq!(item(1), item(0));
    assert_eq!(item(2), item(0));
    assert_ne!(item(5), item(0));
    assert_eq!(item(6), item(5));
}

// AcpJsonRpcConnection.test.ts:983
#[tokio::test]
async fn keeps_one_answer_when_an_earlier_tool_reports_progress_mid_stream() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let env = [("T3_ACP_EMIT_BACKGROUND_TOOL_DURING_ANSWER", "1")];
    let events = events_of_a_prompt(&agents, &env).await;
    assert_eq!(
        tags(&events),
        [
            "ToolCallUpdated",
            "AssistantItemStarted",
            "ContentDelta",
            "ContentDelta",
            "ToolCallUpdated",
            "ContentDelta",
            "ToolCallUpdated",
            "ContentDelta",
            "AssistantItemCompleted"
        ]
    );
    let item_ids: HashSet<_> = events
        .iter()
        .filter(|event| event["_tag"] != "ToolCallUpdated")
        .map(|event| event["itemId"].as_str().unwrap())
        .collect();
    assert_eq!(item_ids.len(), 1);
}

// AcpJsonRpcConnection.test.ts:1029
#[tokio::test]
async fn emits_status_only_tool_updates_through_completion() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let env = [("T3_ACP_EMIT_GENERIC_TOOL_PLACEHOLDERS", "1")];
    let events = events_of_a_prompt(&agents, &env).await;
    let tool_calls: Vec<_> = events
        .iter()
        .map(|event| {
            let tool_call = &event["toolCall"];
            [&event["_tag"], &tool_call["status"], &tool_call["title"]]
        })
        .collect();
    assert_eq!(
        json!(tool_calls),
        json!([
            ["ToolCallUpdated", "pending", "Read file"],
            ["ToolCallUpdated", "inProgress", "Read file"],
            ["ToolCallUpdated", "completed", "Read file"],
        ])
    );
}

/// The values of every `session/set_config_option` the agent read.
fn config_values(request_log: &Path) -> Vec<Value> {
    received(request_log)
        .iter()
        .filter(|message| message["method"] == "session/set_config_option")
        .map(|message| message["params"]["value"].clone())
        .collect()
}

// AcpJsonRpcConnection.test.ts:1522
#[tokio::test]
async fn rejects_invalid_config_option_values_before_sending_them() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let request_log = agents.path("requests.ndjson");
    let runtime = agents
        .started(&[("T3_ACP_REQUEST_LOG_PATH", request_log.to_str().unwrap())])
        .await;
    let error = within(runtime.set_model("composer-2[fast=false]"))
        .await
        .unwrap_err();
    assert_eq!((error.tag(), error.code), ("AcpRequestError", -32602));
    let message = error.to_string();
    assert!(
        message.contains(
            "Invalid value \"composer-2[fast=false]\" for session config option \"model\""
        ),
        "{message}"
    );
    assert!(message.contains("composer-2[fast=true]"), "{message}");
    // The agent answers it only after reading every earlier line.
    within(runtime.request("_test/environment", json!({})))
        .await
        .unwrap();
    assert!(config_values(&request_log).is_empty());
    agents.close(&runtime).await;
}

// AcpJsonRpcConnection.test.ts:1572
#[tokio::test]
async fn sends_configured_custom_models_the_agent_does_not_advertise() {
    let Some(agents) = Agents::mock().await else {
        return;
    };
    let request_log = agents.path("requests.ndjson");
    let mut options = agents.options(&[("T3_ACP_REQUEST_LOG_PATH", request_log.to_str().unwrap())]);
    options.custom_models = Some(vec!["cline-free/custom-model".to_owned()]);
    let runtime = agents.make(options).await;
    within(runtime.start()).await.unwrap();
    within(runtime.set_model("cline-free/custom-model"))
        .await
        .unwrap();
    let error = within(runtime.set_model("unconfigured/model"))
        .await
        .unwrap_err();
    assert_eq!(error.tag(), "AcpRequestError");
    within(runtime.request("_test/environment", json!({})))
        .await
        .unwrap();
    assert_eq!(config_values(&request_log), ["cline-free/custom-model"]);
    agents.close(&runtime).await;
}
