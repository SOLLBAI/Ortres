//! A whole conversation through the adapter the Antigravity driver makes.

use std::sync::atomic::{AtomicUsize, Ordering};

use futures::FutureExt;
use ortres_provider::provider_adapter_input::ProviderAdapterV2RuntimeRequestResponseInput;
use ortres_provider::provider_core::server_driver::ProviderDriverCreateInput;
use pretty_assertions::assert_eq;

use super::super::*;
use super::harness::*;
use super::mock_agent::{Agent, PromptFn, SESSION_ID};
use crate::provider::drivers::antigravity_driver::AntigravityDriverSettings;
use crate::provider::drivers::antigravity_driver::code::create_antigravity_provider_instance;
use crate::provider::drivers::antigravity_driver::driver_tests::Fixture;

/// Runs a command once the user allows it, reports usage and answers.
async fn approved_command(agent: Agent) -> Result<Value, AcpError> {
    let tool = json!({
        "toolCallId": "call_echo",
        "kind": "execute",
        "title": "echo hello",
        "status": "pending",
        "rawInput": { "CommandLine": "echo hello" },
    });
    let mut started = tool.clone();
    started["sessionUpdate"] = json!("tool_call");
    agent.send(started).await;
    let answer = agent
        .request_permission(json!({
            "sessionId": SESSION_ID,
            "toolCall": tool,
            "options": [
                { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
                { "optionId": "deny", "name": "Deny", "kind": "reject_once" },
            ],
        }))
        .await?;
    assert_eq!(
        answer,
        json!({ "outcome": { "outcome": "selected", "optionId": "allow" } })
    );
    for update in [
        json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call_echo",
            "status": "completed",
            "rawOutput": "hello",
        }),
        json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "Done." },
        }),
        json!({ "sessionUpdate": "usage_update", "used": 2500, "size": 10_000 }),
    ] {
        agent.send(update).await;
    }
    Ok(json!({
        "stopReason": "end_turn",
        "usage": {
            "inputTokens": 2181,
            "outputTokens": 23,
            "totalTokens": 14_323,
            "cachedReadTokens": 12_119,
            "cachedWriteTokens": 0,
            "thoughtTokens": 19,
        },
    }))
}

#[tokio::test]
async fn runs_a_whole_turn_through_the_adapter_of_the_driver() {
    let prompts = Arc::new(AtomicUsize::new(0));
    let prompt: PromptFn = Arc::new(move |agent, _, options| {
        if let Some(dispatched) = options.dispatched {
            dispatched.succeed(());
        }
        if prompts.fetch_add(1, Ordering::SeqCst) == 0 {
            return approved_command(agent).boxed();
        }
        let error = AcpError::internal_error(Some("The model could not answer."), None);
        async { Err(error) }.boxed()
    });
    let fixture = Fixture::new();
    let mut env = fixture.env();
    env.acp.session_runtime = Agent::layer(prompt);
    let scope = env.scope.clone();
    let input = ProviderDriverCreateInput {
        instance_id: "antigravity".to_owned(),
        display_name: None,
        accent_color: None,
        environment: Vec::new(),
        enabled: true,
        config: AntigravityDriverSettings::default(),
        inference_server_id: None,
    };
    let made = soon(create_antigravity_provider_instance(input, env, &scope))
        .await
        .unwrap_or_else(|error| panic!("{}", error.detail));
    let workspace = tempfile::tempdir().expect("a workspace");
    let cwd = workspace.path().to_string_lossy().into_owned();
    let mut supervised = policy(&cwd);
    supervised["runtimeMode"] = json!("approval-required");
    let thread = "thread-antigravity-whole-turn";
    let open = open_input(thread, selection(&[]), supervised.clone());
    let runtime = soon(made.instance.orchestration_adapter.open_session(open))
        .await
        .expect("the session opens");
    let mut session = Session::of(runtime, thread, &cwd, supervised.clone()).await;

    let mut turn = session.turn(1, "Run echo hello", false);
    turn["runtimePolicy"] = supervised.clone();
    session.start_input(turn).await;
    let mut events = session
        .until(|event| {
            event["type"] == "runtime_request.updated"
                && event["runtimeRequest"]["status"] == "pending"
        })
        .await;
    let request = &events.last().unwrap()["runtimeRequest"]["id"];
    let allow: ProviderAdapterV2RuntimeRequestResponseInput =
        serde_json::from_value(json!({ "requestId": request, "decision": "accept" })).unwrap();
    soon(session.runtime.respond_to_runtime_request(allow))
        .await
        .expect("the answer is taken");
    events.extend(session.through_terminal().await);
    assert_eq!(events.last().unwrap()["status"], "completed");
    let tool = last_item(&events, "call_echo").expect("the command");
    assert_eq!(tool["type"], "command_execution");
    assert_eq!(tool["status"], "completed");
    assert!(events.iter().any(|event| {
        event["turnItem"]["type"] == "assistant_message" && event["turnItem"]["text"] == "Done."
    }));
    let ended = events
        .iter()
        .rfind(|event| event["type"] == "provider_turn.updated")
        .expect("the provider turn");
    // Antigravity's input leaves out cached reads; ours counts them.
    assert_eq!(
        ended["providerTurn"]["turnTokenUsage"],
        json!({
            "usageScope": "main_agent",
            "usageStatus": "complete",
            "hasSubagents": false,
            "inputTokens": 14_300,
            "outputTokens": 23,
            "cachedInputTokens": 12_119,
            "cacheCreationTokens": 0,
            "reasoningTokens": 19,
        })
    );

    let mut turn = session.turn(2, "Try again", false);
    turn["runtimePolicy"] = supervised;
    session.start_input(turn).await;
    let failed = session.through_terminal().await.pop().unwrap();
    assert_eq!(failed["status"], "failed");
    // An ACP error's own text stays out of the thread; the flavor names no failure of its own.
    assert_eq!(failed["failure"]["message"], "Provider turn failed.");
    assert_eq!(failed["failure"]["class"], "provider_error");
}
