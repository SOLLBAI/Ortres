//! Which model, mode and options a session gets, over an agent that keeps them as a real one does.

use pretty_assertions::assert_eq;

use super::*;
use crate::provider_acp::server_adapter::acp_wire_test_support::{
    WireGate, WireScript, WireServices, WireSession, answer as reply, outbound, selection,
};
use crate::provider_acp::server_session_config::{
    ACP_EMPTY_OPTION_VALUE, ACP_SESSION_MODE_OPTION_ID, acp_provider_option_descriptors,
};
use crate::provider_options::ModelSelection;

const SESSION_ID: &str = "mock-session-1";
const FAST: &str = "composer-2[fast=true]";

fn select(id: &str, category: &str, current: &str, values: &[(&str, &str)]) -> Value {
    let options: Vec<Value> = values
        .iter()
        .map(|(value, name)| json!({ "value": value, "name": name }))
        .collect();
    json!({
        "type": "select",
        "id": id,
        "name": id,
        "category": category,
        "currentValue": current,
        "options": options,
    })
}

fn mode_option(category: &str, ids: &[&str], current: &str) -> Value {
    let values: Vec<_> = ids.iter().map(|id| (*id, *id)).collect();
    select("mode", category, current, &values)
}

fn model_option(current: &str) -> Value {
    let models = [
        ("default", "Auto"),
        ("composer-2", "Composer 2"),
        (FAST, "Composer 2 Fast"),
    ];
    select("model", "model", current, &models)
}

const MODES: [&str; 3] = ["ask", "architect", "code"];

/// The mock agent's options.
fn options(mode: &str, model: &str) -> Vec<Value> {
    vec![mode_option("mode", &MODES, mode), model_option(model)]
}

fn initialized() -> Vec<Value> {
    vec![
        outbound("initialize", json!("<any>")),
        reply(
            "initialize",
            json!({
                "protocolVersion": 1,
                "agentCapabilities": { "loadSession": true },
                "authMethods": [],
            }),
        ),
    ]
}

fn new_session(options: &[Value]) -> Vec<Value> {
    let mut frames = initialized();
    frames.push(outbound("session/new", json!("<any>")));
    let setup = json!({ "sessionId": SESSION_ID, "configOptions": options });
    frames.push(reply("session/new", setup));
    frames
}

/// The agent takes `value` and answers with its options after that.
fn sets(id: &str, value: &str, after: &[Value]) -> Vec<Value> {
    vec![
        sends_option(id, value),
        reply(
            "session/set_config_option",
            json!({ "configOptions": after }),
        ),
    ]
}

fn sends_option(id: &str, value: &str) -> Value {
    outbound(
        "session/set_config_option",
        json!({ "sessionId": SESSION_ID, "configId": id, "value": value }),
    )
}

/// `T3_ACP_FAIL_SET_MODE_CONFIG_OPTION`.
fn refuses_mode(value: &str) -> Vec<Value> {
    let mut refused = reply("session/set_config_option", Value::Null);
    refused["frame"] = json!({
        "kind": "response",
        "method": "session/set_config_option",
        "error": {
            "code": -32602,
            "message": "Mock invalid params for session/set_config_option",
        },
    });
    vec![sends_option("mode", value), refused]
}

fn prompts(updates: Vec<Value>) -> Vec<Value> {
    let mut frames = vec![outbound("session/prompt", json!("<any>"))];
    frames.extend(updates.into_iter().map(|update| {
        json!({
            "type": "emit_inbound",
            "label": "session/update",
            "frame": {
                "kind": "notification",
                "method": "session/update",
                "params": in_session(update),
            },
        })
    }));
    frames.push(reply("session/prompt", json!({ "stopReason": "end_turn" })));
    frames
}

async fn adapter_of(
    script: &WireScript,
    configure: impl FnOnce(&mut AcpSessionFlavor),
) -> (WireServices, AcpAdapterV2) {
    let agent = script.clone();
    let mut flavor = AcpSessionFlavor::new(
        "test".to_owned(),
        acp_provider_capabilities_v2(),
        Arc::new(move |input: Input| {
            let runtime: AcpRuntimeRef = agent.runtime(input);
            Box::pin(std::future::ready(Ok(runtime)))
        }),
    );
    configure(&mut flavor);
    let services = WireServices::make();
    let adapter = make_acp_adapter_v2(
        AcpSessionOptions {
            instance_id: "instance".to_owned(),
            flavor: Arc::new(flavor),
            self_invocation: SelfInvocation {
                command: "t3".to_owned(),
                entrypoint: None,
            },
            client_terminals: None,
            native_logging: None,
            continuation_requests: None,
            test_hooks: None,
        },
        services.services.clone(),
    )
    .await;
    (services, adapter)
}

/// The start error of a turn on `model_selection`.
async fn refused_start(
    session: &WireSession,
    ordinal: u64,
    model_selection: ModelSelection,
) -> (Option<bool>, Value) {
    let started = soon(
        session
            .runtime
            .start_turn(session.turn(ordinal, model_selection)),
    )
    .await;
    let Err(ProviderAdapterV2Error::TurnStart {
        refused_before_prompt,
        cause: Some(cause),
        ..
    }) = started
    else {
        panic!("the start must fail");
    };
    (refused_before_prompt, *cause)
}

// 2565
#[tokio::test]
async fn refreshes_instructions_and_native_mode_when_the_interaction_mode_changes() {
    let url = |name: &str| format!("https://agentclientprotocol.com/protocol/session-modes#{name}");
    let (agent, plan, autopilot) = (url("agent"), url("plan"), url("autopilot"));
    let copilot = [agent.as_str(), plan.as_str(), autopilot.as_str()];
    for (category, modes) in [
        ("mode", ["ask", "architect", "code"]),
        ("mode", copilot),
        // Without a `mode` category, T3 derives no mode state and only the config option switches.
        ("collaboration_mode", copilot),
    ] {
        let [build, plan, _] = modes;
        let options = |mode: &str, model: &str| {
            vec![mode_option(category, &modes, mode), model_option(model)]
        };
        let script = WireScript::new(
            [
                new_session(&options(build, "default")),
                // 0 to 3: Build keeps the agent's advertised mode.
                prompts(vec![]),
                prompts(vec![]),
                prompts(vec![]),
                prompts(vec![]),
                sets("mode", plan, &options(plan, "default")),
                prompts(vec![]),
                prompts(vec![]),
                sets("mode", build, &options(build, "default")),
                prompts(vec![]),
                sets("model", "composer-2", &options(build, "composer-2")),
                prompts(vec![]),
            ]
            .concat(),
        );
        let (_services, adapter) = adapter_of(&script, |_| {}).await;
        let model = selection("default", &[]);
        let mut session = WireSession::open(&adapter, "full-access", model, None)
            .await
            .unwrap();
        // The test host marks new instructions with a prefix.
        for (ordinal, mode, text, instructed) in [
            (0, "default", "/compact", false),
            (1, "default", "  /repro-skill", false),
            (2, "default", "First default request.", true),
            (3, "default", "Second default request.", false),
            (4, "plan", "Plan this change.", true),
            (5, "plan", "Continue planning.", false),
            (6, "default", "Implement the change.", true),
            (7, "default", "Switch models.", false),
        ] {
            let model = if ordinal == 7 {
                "composer-2"
            } else {
                "default"
            };
            let mut input = json!(session.turn(ordinal, selection(model, &[])));
            input["runtimePolicy"]["interactionMode"] = json!(mode);
            input["message"]["text"] = json!(text);
            let input = serde_json::from_value(input).unwrap();
            soon(session.runtime.start_turn(input)).await.unwrap();
            let events = session.collect_turn().await;
            assert_eq!(events.last().unwrap()["status"], "completed", "{text}");
            let prompt = script.prompts().pop().unwrap();
            let blocks = prompt["prompt"].as_array().unwrap();
            let expected = if instructed {
                format!("[instructions]{text}")
            } else {
                text.to_owned()
            };
            assert_eq!(blocks[0]["text"], expected);
            match ordinal {
                0 | 1 | 3 => assert_eq!(blocks.len(), 1, "{text}"),
                2 => {
                    assert_eq!(blocks.len(), 2);
                    assert!(prompt.to_string().contains("<runtime_info>"));
                }
                7 => {
                    assert_eq!(blocks.len(), 2);
                    assert!(prompt.to_string().contains("as composer-2"));
                }
                _ => {}
            }
        }
        session.close(&script).await;
    }
}

// 3037
#[tokio::test]
async fn does_not_mark_a_start_whose_session_setup_failed_as_refused_before_its_prompt() {
    let script = WireScript::new(
        [
            new_session(&options("ask", "default")),
            sets("model", "composer-2", &options("ask", "composer-2")),
            refuses_mode("code"),
        ]
        .concat(),
    );
    let (_services, adapter) = adapter_of(&script, |_| {}).await;
    let opened = selection("composer-2", &[]);
    let session = WireSession::open(&adapter, "full-access", opened, None)
        .await
        .unwrap();
    let with_mode = selection("composer-2", &[(ACP_SESSION_MODE_OPTION_ID, "code")]);
    let (refused, cause) = refused_start(&session, 1, with_mode).await;
    assert_ne!(cause["_tag"], "ProviderCompactionUnsupportedError");
    assert_ne!(refused, Some(true));
    // The start reached the mode step the agent rejected, and sent no prompt.
    assert!(script.prompts().is_empty());
    session.close(&script).await;
}

// 3118
#[tokio::test]
async fn reapplies_a_selection_after_a_switch_away_from_it_failed_partway() {
    let script = WireScript::new(
        [
            new_session(&options("ask", "default")),
            sets("model", "composer-2", &options("ask", "composer-2")),
            sets("model", FAST, &options("ask", FAST)),
            refuses_mode("code"),
            // The native model was left on B, so the turn on A must set it back first.
            sets("model", "composer-2", &options("ask", "composer-2")),
            prompts(vec![]),
        ]
        .concat(),
    );
    let (_services, adapter) = adapter_of(&script, |_| {}).await;
    let selection_a = selection("composer-2", &[]);
    let mut session = WireSession::open(&adapter, "full-access", selection_a.clone(), None)
        .await
        .unwrap();
    let selection_b = selection(FAST, &[(ACP_SESSION_MODE_OPTION_ID, "code")]);
    refused_start(&session, 1, selection_b).await;
    session.start(2, selection_a).await;
    let events = session.collect_turn().await;
    assert_eq!(events.last().unwrap()["status"], "completed");
    session.close(&script).await;
}

// 3205
#[tokio::test]
async fn reports_a_mode_the_agent_left_itself_so_picking_it_again_is_sent() {
    let options = |mode: &str| vec![mode_option("mode", &["ask", "architect"], mode)];
    let left = json!({ "sessionUpdate": "current_mode_update", "currentModeId": "ask" });
    let script = WireScript::new(
        [
            new_session(&options("ask")),
            sets("mode", "architect", &options("architect")),
            prompts(vec![left]),
            prompts(vec![]),
            sets("mode", "architect", &options("architect")),
            prompts(vec![]),
        ]
        .concat(),
    );
    let (_services, adapter) = adapter_of(&script, |_| {}).await;
    let picked = |mode: &str| selection("default", &[("mode", mode)]);
    let mut session = WireSession::open(&adapter, "full-access", picked("architect"), None)
        .await
        .unwrap();
    let mut reported = Vec::new();
    // The thread follows the agent to ask; only the user's renewed pick sets architect again.
    for (ordinal, mode) in [(1, "architect"), (2, "ask"), (3, "architect")] {
        session.start(ordinal, picked(mode)).await;
        reported.extend(
            session
                .collect_turn()
                .await
                .into_iter()
                .filter(|event| event["type"] == "thread_model_selection.updated")
                .map(|event| json!([event["threadId"], event["instanceId"], event["changes"]])),
        );
    }
    let changes = json!([{ "id": "mode", "from": "architect", "to": "ask" }]);
    assert_eq!(
        reported,
        [json!([session.thread_id(), "instance", changes])]
    );
    session.close(&script).await;
}

/// `T3_ACP_DELAY_LOAD_SESSION_AFTER_REPLAY`: the load is usable before its answer comes.
fn loads_provisionally() -> Vec<Value> {
    let mut frames = initialized();
    frames.push(outbound("session/load", json!("<any>")));
    frames.push(reply("session/load", json!({})));
    frames
}

fn late_setup() -> Value {
    json!({ "configOptions": options("ask", "default") })
}

fn has_model(options: &[Value]) -> bool {
    options.iter().any(|option| option["category"] == "model")
}

fn publishes(flavor: &mut AcpSessionFlavor) -> Arc<Mutex<Vec<Vec<Value>>>> {
    let published: Arc<Mutex<Vec<Vec<Value>>>> = Arc::default();
    let log = Arc::clone(&published);
    flavor.on_session_configuration_update = Some(Arc::new(move |options, _, _| {
        lock(&log).push(options);
        Box::pin(std::future::ready(()))
    }));
    published
}

// 5411
#[tokio::test]
async fn enables_model_switching_when_a_session_load_answers_after_replay_idle() {
    let script = WireScript::new(loads_provisionally());
    let mut published = None;
    let (_services, adapter) =
        adapter_of(&script, |flavor| published = Some(publishes(flavor))).await;
    let published = published.unwrap();
    let model = selection("default", &[]);
    let mut session = WireSession::open(&adapter, "full-access", model, Some(SESSION_ID))
        .await
        .unwrap();
    script.adopt_late_setup(&late_setup());
    let events = session.sent_events().await;
    let provider_session = events
        .iter()
        .rfind(|event| event["type"] == "provider_session.updated")
        .expect("the capability is published");
    assert_eq!(
        provider_session["providerSession"]["capabilities"]["sessions"]["supportsModelSwitchInSession"],
        true
    );
    // Registry agents fill their model picker from this callback.
    let with_model = lock(&published)
        .iter()
        .filter(|options| has_model(options))
        .count();
    assert_eq!(with_model, 1);
    session.close(&script).await;
}

fn when_adopted(flavor: &mut AcpSessionFlavor) -> AcpDeferred {
    let handled = AcpDeferred::new();
    let done = handled.clone();
    flavor.on_session_event = Some(Arc::new(move |event, _| {
        if event["_tag"] == "SessionSetupAdopted" {
            done.succeed(());
        }
        Box::pin(std::future::ready(()))
    }));
    handled
}

// 5488
#[tokio::test]
async fn applies_the_threads_model_after_a_late_session_load_that_lands_during_open() {
    let script = WireScript::new(
        [
            loads_provisionally(),
            sets("model", "composer-2", &options("ask", "composer-2")),
            prompts(vec![]),
        ]
        .concat(),
    );
    let published: Arc<Mutex<Vec<Vec<Value>>>> = Arc::default();
    let publishing = AcpDeferred::new();
    let (_services, adapter) = adapter_of(&script, |flavor| {
        let handled = when_adopted(flavor);
        let (log, publishing) = (Arc::clone(&published), publishing.clone());
        let first = AtomicBool::new(true);
        // Holds the publication of `open_session` until the adapter saw the late answer, so the
        // adoption overlaps the configuration.
        flavor.on_session_configuration_update = Some(Arc::new(move |options, _, _| {
            let (log, handled) = (Arc::clone(&log), handled.clone());
            let first = first.swap(false, Ordering::SeqCst);
            publishing.succeed(());
            Box::pin(async move {
                if first {
                    handled.wait().await;
                }
                lock(&log).push(options);
            })
        }));
    })
    .await;
    let model = selection("composer-2", &[]);
    let late = async {
        soon(publishing.wait()).await;
        script.adopt_late_setup(&late_setup());
    };
    let (session, ()) = futures::join!(
        WireSession::open(&adapter, "full-access", model.clone(), Some(SESSION_ID)),
        late
    );
    let mut session = session.unwrap();
    settle().await;
    // The script expects the write of the model, which the provisional setup did not offer.
    session.start(1, model).await;
    let events = session.collect_turn().await;
    assert_eq!(events.last().unwrap()["status"], "completed");
    assert!(has_model(lock(&published).last().unwrap()));
    session.close(&script).await;
}

// 5595
#[tokio::test]
async fn restores_the_native_build_mode_after_a_plan_turn_that_followed_a_late_session_load() {
    for adopted_before_configuration in [false, true] {
        let plans = sets("mode", "architect", &options("architect", "default"));
        // Configured against the adopted setup, `open_session` already switched to Plan; either
        // way the first turn runs in Plan.
        let gate = if adopted_before_configuration {
            WireGate::new(&["get_mode_state"])
        } else {
            WireGate::default()
        };
        let script = WireScript::gated(
            [
                loads_provisionally(),
                plans,
                prompts(vec![]),
                sets("mode", "ask", &options("ask", "default")),
                prompts(vec![]),
            ]
            .concat(),
            gate.clone(),
        );
        let mut handled = None;
        let (_services, adapter) =
            adapter_of(&script, |flavor| handled = Some(when_adopted(flavor))).await;
        let handled = handled.unwrap();
        let late = async {
            if adopted_before_configuration {
                gate.wait_for_reached("get_mode_state").await;
                script.adopt_late_setup(&late_setup());
                soon(handled.wait()).await;
                gate.release("get_mode_state");
            }
        };
        let model = selection("default", &[]);
        let planning =
            json!({ "runtimeMode": "full-access", "interactionMode": "plan", "cwd": "/work" });
        let (session, ()) = futures::join!(
            WireSession::open_with(&adapter, planning, model.clone(), Some(SESSION_ID)),
            late
        );
        let mut session = session.unwrap();
        if !adopted_before_configuration {
            script.adopt_late_setup(&late_setup());
            soon(handled.wait()).await;
        }
        settle().await;
        assert!(script.prompts().is_empty());
        for (ordinal, mode) in [(0, "plan"), (1, "default")] {
            let mut input = json!(session.turn(ordinal, model.clone()));
            input["runtimePolicy"]["interactionMode"] = json!(mode);
            let input = serde_json::from_value(input).unwrap();
            soon(session.runtime.start_turn(input)).await.unwrap();
            let events = session.collect_turn().await;
            assert_eq!(events.last().unwrap()["status"], "completed", "{mode}");
        }
        session.close(&script).await;
    }
}

// 8265
#[tokio::test]
async fn keeps_an_agents_empty_valued_default_choice_selectable() {
    let agent = |current: &str| {
        let choices = [("", "Copilot"), ("example", "example")];
        let mut agent = select("agent", "_agent", current, &choices);
        agent["name"] = json!("Agent");
        [vec![agent], options("ask", "default")].concat()
    };
    let script = WireScript::new(
        [
            new_session(&agent("")),
            sets("agent", "example", &agent("example")),
            sets("agent", "", &agent("")),
            prompts(vec![]),
        ]
        .concat(),
    );
    let shown: Arc<Mutex<Option<Value>>> = Arc::default();
    let log = Arc::clone(&shown);
    let (_services, adapter) = adapter_of(&script, |flavor| {
        flavor.on_session_configuration_update = Some(Arc::new(move |options, mode_state, _| {
            let descriptors = json!(acp_provider_option_descriptors(
                Some(&options),
                mode_state.as_ref()
            ));
            *lock(&log) = descriptors
                .as_array()
                .unwrap()
                .iter()
                .find(|descriptor| descriptor["id"] == "agent")
                .cloned();
            Box::pin(std::future::ready(()))
        }));
    })
    .await;
    let custom = selection("default", &[("agent", "example")]);
    let mut session = WireSession::open(&adapter, "full-access", custom, None)
        .await
        .unwrap();
    assert_eq!(
        *lock(&shown),
        Some(json!({
            "id": "agent",
            "label": "Agent",
            "type": "select",
            "options": [
                { "id": ACP_EMPTY_OPTION_VALUE, "label": "Copilot" },
                { "id": "example", "label": "example" },
            ],
            "currentValue": "example",
        }))
    );
    let default = selection("default", &[("agent", ACP_EMPTY_OPTION_VALUE)]);
    session.start(1, default).await;
    let events = session.collect_turn().await;
    assert_eq!(events.last().unwrap()["status"], "completed");
    let current = lock(&shown).as_ref().unwrap()["currentValue"].clone();
    assert_eq!(current, ACP_EMPTY_OPTION_VALUE);
    session.close(&script).await;
}
