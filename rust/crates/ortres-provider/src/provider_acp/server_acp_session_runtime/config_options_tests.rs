#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(clippy::result_large_err)]

use pretty_assertions::assert_eq;

use super::*;
use crate::acp_client::tests::{exchange, initialize, success};
use crate::acp_connection::tests::{Peer, within};
use crate::acp_session_config::extract_model_config_id;
use crate::provider_acp::server_adapter::acp_session_runtime_options::AcpSessionRuntimeOptions;
use crate::server_acp_session_runtime::connection::AcpStartState;
use crate::server_acp_session_runtime::state::tests::{
    ROOT, config, options, queued, runtime, started, tags,
};

const SET: &str = "session/set_config_option";

fn select(id: &str, category: &str, current: &str, values: &[&str]) -> Value {
    let options: Vec<Value> = values
        .iter()
        .map(|value| json!({ "value": value, "name": value }))
        .collect();
    json!({
        "id": id,
        "name": id,
        "category": category,
        "type": "select",
        "currentValue": current,
        "options": options,
    })
}

fn models(current: &str) -> Value {
    let values = ["default", "composer-2[fast=true]", "gpt-5.4"];
    select("model", "model", current, &values)
}

fn web_search(current: bool) -> Value {
    json!({ "id": "web", "name": "Web", "type": "boolean", "currentValue": current })
}

fn text(value: &str) -> OptionValue {
    OptionValue::String(value.to_owned())
}

/// A v1 session that `setup` answered `session/new`.
async fn session(options: AcpSessionRuntimeOptions, setup: Value) -> (AcpRuntimeState, Peer) {
    let (state, mut peer) = runtime(options).await;
    let agent = state.connection.acp.agent();
    initialize(agent, &mut peer, json!({ "protocolVersion": 1 })).await;
    let core = &state.core;
    core.project(|updates| {
        updates.config_options = Arc::new(session_config_options_from_setup(&setup));
        updates.mode_state = parse_session_mode_state(&setup);
        None::<AcpParsedSessionEvent>
    });
    *lock(&core.model_config_id) = extract_model_config_id(&setup);
    *lock(&core.start_state) = AcpStartState::Started(started(ROOT));
    (state, peer)
}

fn with_options(config_options: &[Value]) -> Value {
    json!({ "configOptions": config_options })
}

/// Nothing was sent before this call.
async fn assert_nothing_sent(state: &AcpRuntimeState, peer: &mut Peer) {
    let probe = state.connection.acp.raw_request("_test/probe", json!({}));
    let (_, request) = exchange(peer, probe, json!({})).await;
    assert_eq!(request["method"], "_test/probe");
}

// AcpJsonRpcConnection.test.ts:1522
#[tokio::test]
async fn rejects_invalid_values_before_sending() {
    let setup = with_options(&[models("default"), web_search(false)]);
    let (state, mut peer) = session(options(), setup).await;
    let error = state.set_model("composer-2[fast=false]").await.unwrap_err();
    assert_eq!(error.tag(), "AcpRequestError");
    assert_eq!(error.code, -32602);
    assert_eq!(
        error.error_message,
        "Invalid value \"composer-2[fast=false]\" for session config option \"model\": expected one of default, composer-2[fast=true], gpt-5.4"
    );
    assert_eq!(
        error.data,
        Some(json!({
            "configId": "model",
            "allowedValues": ["default", "composer-2[fast=true]", "gpt-5.4"],
            "receivedValue": "composer-2[fast=false]",
        }))
    );
    for (config_id, value, message, data) in [
        (
            " web ",
            text("yes"),
            "Invalid value \"yes\" for session config option \"web\": expected boolean",
            json!({ "configId": "web", "expectedType": "boolean", "receivedValue": "yes" }),
        ),
        (
            "model",
            OptionValue::Bool(true),
            "Invalid value true for session config option \"model\": expected string",
            json!({ "configId": "model", "expectedType": "string", "receivedValue": true }),
        ),
    ] {
        let allow = AcpSetConfigOptionOptions {
            allow_unlisted_value: true,
            resend_current_value: false,
        };
        let error = state
            .set_config_option(config_id, &value, allow)
            .await
            .unwrap_err();
        assert_eq!(
            (error.code, error.error_message.as_str()),
            (-32602, message)
        );
        assert_eq!(error.data, Some(data));
    }
    assert_nothing_sent(&state, &mut peer).await;
}

// AcpJsonRpcConnection.test.ts:1572
#[tokio::test]
async fn sends_configured_custom_models_the_agent_does_not_advertise() {
    let mut options = options();
    options.custom_models = Some(vec!["cline-free/custom-model".to_owned()]);
    let effort = select("effort", "thought_level", "low", &["low"]);
    let setup = with_options(&[models("default"), effort.clone()]);
    let (state, mut peer) = session(options, setup).await;
    let answer = with_options(&[models("cline-free/custom-model"), effort]);
    let set = async {
        state.set_model("cline-free/custom-model").await?;
        Ok(json!({}))
    };
    let (_, request) = exchange(&mut peer, set, answer).await;
    assert_eq!(request["method"], SET);
    assert_eq!(
        request["params"],
        json!({ "sessionId": ROOT, "configId": "model", "value": "cline-free/custom-model" })
    );
    let error = state.set_model("unconfigured/model").await.unwrap_err();
    assert_eq!(error.code, -32602);
    // Only the model option takes a custom model.
    let custom = text("cline-free/custom-model");
    let none = AcpSetConfigOptionOptions::default();
    let refused = state.set_config_option("effort", &custom, none).await;
    assert_eq!(refused.unwrap_err().code, -32602);
    assert_nothing_sent(&state, &mut peer).await;
}

#[tokio::test]
async fn the_answer_replaces_the_options_and_is_published() {
    let (state, mut peer) = session(options(), with_options(&[models("default")])).await;
    let core = &state.core;
    let changes = core.session_change_count();
    let answer = with_options(&[models("gpt-5.4")]);
    let none = AcpSetConfigOptionOptions::default();
    let value = text("gpt-5.4");
    let set = state.set_config_option("model", &value, none);
    let (response, _) = exchange(&mut peer, set, answer.clone()).await;
    assert_eq!(response, answer);
    assert_eq!(*core.config_options(), [models("gpt-5.4")]);
    assert_eq!(core.session_change_count(), changes + 1);
    let events = queued(core);
    assert_eq!(tags(&events), ["ConfigOptionsUpdated"]);
    assert_eq!(events[0]["configOptions"], answer["configOptions"]);
    assert_eq!(events[0]["rawPayload"], answer);
}

#[tokio::test]
async fn an_update_before_the_answer_wins() {
    let (state, mut peer) = session(options(), with_options(&[models("default")])).await;
    let core = &state.core;
    let newer = config(ROOT, "code", "gpt-5.4");
    let old = with_options(&[select("mode", "mode", "ask", &["ask", "code"])]);
    let (set, ()) = within(async {
        tokio::join!(state.set_model("gpt-5.4"), async {
            let request = peer.recv().await;
            peer.send(&json!({
                "jsonrpc": "2.0", "method": "session/update", "params": newer,
            }));
            peer.send(&success(&request, old));
        })
    })
    .await;
    assert_eq!(set, Ok(()));
    assert_eq!(
        json!(*core.config_options()),
        newer["update"]["configOptions"]
    );
    let events = queued(core);
    let published: Vec<_> = events
        .iter()
        .filter(|event| event["_tag"] == "ConfigOptionsUpdated")
        .map(|event| &event["configOptions"])
        .collect();
    assert_eq!(published, [&newer["update"]["configOptions"]]);
}

#[tokio::test]
async fn sends_a_value_that_is_set_only_when_told_to() {
    let setup = with_options(&[models("default"), web_search(true)]);
    let (state, mut peer) = session(options(), setup.clone()).await;
    let none = AcpSetConfigOptionOptions::default();
    for (config_id, value) in [("model", text("default")), ("web", OptionValue::Bool(true))] {
        let same = state.set_config_option(config_id, &value, none).await;
        assert_eq!(same, Ok(setup.clone()));
    }
    let resend = AcpSetConfigOptionOptions {
        allow_unlisted_value: false,
        resend_current_value: true,
    };
    let on = OptionValue::Bool(true);
    let set = state.set_config_option("web", &on, resend);
    let (_, request) = exchange(&mut peer, set, setup).await;
    assert_eq!(
        request["params"],
        json!({ "sessionId": ROOT, "configId": "web", "type": "boolean", "value": true })
    );
}

#[tokio::test]
async fn an_unlisted_value_is_sent_when_allowed() {
    let setup = with_options(&[models("default")]);
    let (state, mut peer) = session(options(), setup.clone()).await;
    let allow = AcpSetConfigOptionOptions {
        allow_unlisted_value: true,
        resend_current_value: false,
    };
    let value = text("hidden");
    let set = state.set_config_option("model", &value, allow);
    let (_, request) = exchange(&mut peer, set, setup.clone()).await;
    assert_eq!(request["params"]["value"], "hidden");
    // An option the agent does not have goes out unchecked.
    let none = AcpSetConfigOptionOptions::default();
    let set = state.set_config_option("unknown", &value, none);
    let (_, request) = exchange(&mut peer, set, setup).await;
    assert_eq!(request["params"]["configId"], "unknown");
}

#[tokio::test]
async fn the_mode_is_first_a_config_option() {
    let mode = |current| select("agent-mode", "mode", current, &["ask", "code", "plan"]);
    let (state, mut peer) = session(options(), with_options(&[mode("ask")])).await;
    let core = &state.core;
    let current = || core.mode_state().unwrap().current_mode_id;
    assert_eq!(state.set_mode("ask").await, Ok(json!({})));
    let answer = with_options(&[mode("code")]);
    let (response, request) = exchange(&mut peer, state.set_mode("code"), answer).await;
    assert_eq!(response, json!({}));
    assert_eq!(request["method"], SET);
    assert_eq!(request["params"]["configId"], "agent-mode");
    assert_eq!(current(), "code");
    // The mode the agent reports counts, not the one that was asked for.
    let answer = with_options(&[mode("ask")]);
    exchange(&mut peer, state.set_mode("plan"), answer).await;
    assert_eq!(current(), "ask");
    let answer = with_options(&[]);
    exchange(&mut peer, state.set_mode("plan"), answer).await;
    assert_eq!(current(), "plan");
}

#[tokio::test]
async fn an_agent_with_only_modes_gets_set_mode() {
    let modes = json!({
        "currentModeId": "ask",
        "availableModes": [{ "id": "ask", "name": "Ask" }, { "id": "code", "name": "Code" }],
    });
    let (state, mut peer) = session(options(), json!({ "modes": modes })).await;
    let (_, request) = exchange(&mut peer, state.set_mode("code"), json!({})).await;
    assert_eq!(request["method"], "session/set_mode");
    assert_eq!(
        request["params"],
        json!({ "sessionId": ROOT, "modeId": "code" })
    );
    assert_eq!(state.core.mode_state().unwrap().current_mode_id, "code");
    assert_eq!(state.set_mode("code").await, Ok(json!({})));
    assert_nothing_sent(&state, &mut peer).await;
}

#[tokio::test]
async fn without_modes_the_option_called_mode_is_set() {
    let (state, mut peer) = session(options(), json!({})).await;
    let (_, request) = exchange(&mut peer, state.set_mode("code"), with_options(&[])).await;
    assert_eq!(request["method"], SET);
    assert_eq!(request["params"]["configId"], "mode");
    assert_eq!(state.core.mode_state(), None);
}

#[tokio::test]
async fn the_model_goes_to_the_model_option_and_set_model_is_its_own_call() {
    let setup = with_options(&[select("llm", "model", "a", &["a", "b"])]);
    let (state, mut peer) = session(options(), setup.clone()).await;
    let set = async { state.set_model("b").await.map(|()| json!({})) };
    let (_, request) = exchange(&mut peer, set, setup).await;
    assert_eq!(request["params"]["configId"], "llm");

    let meta = json!({ "effort": "high" });
    let set_model = state.set_session_model("b", Some(&meta));
    let (_, request) = exchange(&mut peer, set_model, json!({})).await;
    assert_eq!(request["method"], "session/set_model");
    assert_eq!(
        request["params"],
        json!({ "sessionId": ROOT, "modelId": "b", "_meta": { "effort": "high" } })
    );

    let (state, mut peer) = session(options(), json!({})).await;
    let set = async { state.set_model("b").await.map(|()| json!({})) };
    let (_, request) = exchange(&mut peer, set, with_options(&[])).await;
    assert_eq!(request["method"], SET);
    assert_eq!(request["params"]["configId"], "model");
}

#[tokio::test]
async fn nothing_is_written_before_the_start() {
    let (state, _peer) = runtime(options()).await;
    let none = AcpSetConfigOptionOptions::default();
    let not_started = state.core.get_started_state().unwrap_err();
    let set = state.set_config_option("model", &text("a"), none).await;
    assert_eq!(set, Err(not_started.clone()));
    assert_eq!(state.set_model("a").await, Err(not_started.clone()));
    let set = state.set_session_model("a", None).await;
    assert_eq!(set, Err(not_started));
}
