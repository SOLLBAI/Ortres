#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `apps/server/src/orchestration-v2/Adapters/KiroAdapterV2.test.ts`. Its permission policy cases
//! are in `server_acp_support`.

use pretty_assertions::assert_eq;

use super::super::apply_kiro_agent::make_kiro_adapter_v2;
use super::*;
use crate::provider_acp::server_adapter::acp_wire_test_support::{
    WireGate, WireScript, WireServices, WireSession, answer, outbound, run_whole_turn, selection,
    soon, whole_turn_frames, wire_input,
};
use crate::provider_acp::server_adapter::compact_tool_output::html_render_from_tool_item;
use crate::provider_acp::server_adapter::node_status::AcpDeferred;
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::ProviderAdapterV2RuntimeRequestResponseInput;
use crate::provider_core::server_driver::ProviderDriverCreateInput;
use crate::provider_core::server_driver_snapshot_test_support::{
    acp_services, create_input, recording_spawner, snapshot_services,
};
use crate::provider_kiro::server_driver::{KiroDriverEnv, create_kiro_provider_instance};
use crate::server_mcp_provider_sessions::HtmlRenderReference;

const SESSION_ID: &str = "sess_abb5e0cf-d4a2-4360-9f03-2f8f0889a707";

type Selected<'a> = &'a [(&'a str, &'a str)];

fn labelled(label: &str, mut entry: Value) -> Value {
    entry["label"] = json!(label);
    entry
}

fn update(session_update: Value) -> Value {
    let kind = session_update["sessionUpdate"].as_str().unwrap().to_owned();
    json!({
        "type": "emit_inbound",
        "label": format!("update.{kind}"),
        "frame": {
            "kind": "notification",
            "method": "session/update",
            "params": { "sessionId": SESSION_ID, "update": session_update },
        },
    })
}

fn kiro_notification(method: &str, params: Value) -> Value {
    json!({
        "type": "emit_inbound",
        "label": method,
        "frame": { "kind": "notification", "method": method, "params": params },
    })
}

/// `KIRO_V3_INITIALIZE`: Kiro CLI 2.27.0 (KAS 0.66.22).
fn kiro_v3_initialize() -> Value {
    json!({
        "protocolVersion": 1,
        "agentCapabilities": {
            "loadSession": true,
            "promptCapabilities": { "image": true, "embeddedContext": true },
            "mcpCapabilities": { "http": true, "sse": true },
            "sessionCapabilities": {
                "list": {},
                "close": {},
                "delete": {},
                "fork": { "_meta": { "kiro": { "messageId": true } } },
            },
            "_meta": {
                "kiro": {
                    "checkpoints": true,
                    "sessionList": true,
                    "policyNotifications": true,
                    "extensionMethods": [
                        "_kiro/session/context",
                        "_kiro/session/compact",
                        "_kiro/knowledge",
                    ],
                    "sessionSources": ["local", "remote"],
                    "sessionListScopes": ["workspace", "user"],
                    "executionTargets": ["local", "cloud-sandbox"],
                    "replayMarking": true,
                },
            },
        },
        "authMethods": [
            { "id": "aws-builder-id", "name": "AWS Builder ID" },
            { "id": "aws-iam-identity-center", "name": "AWS IAM Identity Center" },
        ],
    })
}

/// `KIRO_V3_INITIALIZE_WITHOUT_EXTENSIONS`.
fn kiro_v3_initialize_without_extensions() -> Value {
    json!({
        "protocolVersion": 1,
        "agentCapabilities": {
            "loadSession": true,
            "promptCapabilities": { "image": true, "embeddedContext": true },
            "mcpCapabilities": { "http": true, "sse": true },
        },
        "authMethods": [],
    })
}

fn option(value: &str, name: &str) -> Value {
    json!({ "value": value, "name": name })
}

fn select_option(id: &str, category: Option<&str>, current: &str, options: Vec<Value>) -> Value {
    let mut select = json!({
        "type": "select", "id": id, "name": id, "currentValue": current, "options": options,
    });
    if let Some(category) = category {
        select["category"] = json!(category);
    }
    select
}

fn autopilot_option(current: &str) -> Value {
    let options = vec![option("on", "Autopilot"), option("off", "Supervised")];
    select_option("autopilot", None, current, options)
}

fn mode_options() -> Vec<Value> {
    vec![
        option("vibe", "Default"),
        option("spec", "Spec"),
        option("plan", "Plan"),
    ]
}

fn mode_option() -> Value {
    select_option("mode", Some("mode"), "vibe", mode_options())
}

fn model_option(current: &str) -> Value {
    let options = vec![
        option("auto", "Auto"),
        option("claude-sonnet", "Claude Sonnet"),
    ];
    select_option("model", Some("model"), current, options)
}

const CLAUDE_EFFORT_LEVELS: &[&str] = &["low", "medium", "high", "xhigh", "max"];
const CLAUDE_4_6_EFFORT_LEVELS: &[&str] = &["low", "medium", "high", "max"];

/// `kiroModelOption`: as 2.27.0 advertises it (fixtures/kiro_model_switch), trimmed to its choices.
fn kiro_model_option(current: &str) -> Value {
    let options = vec![
        option("auto", "Auto"),
        option("claude-opus-5.5", "Claude Opus 5.5"),
        option("claude-opus-4.6", "Claude Opus 4.6"),
        option("claude-sonnet-4.5", "Claude Sonnet 4.5"),
    ];
    select_option("model", Some("model"), current, options)
}

fn effort_option(current: &str, levels: &[&str]) -> Value {
    let options = levels.iter().map(|level| option(level, level)).collect();
    select_option("effortLevel", Some("thought_level"), current, options)
}

fn set_config(config_id: &str, value: &str) -> Value {
    outbound(
        "session/set_config_option",
        json!({ "sessionId": SESSION_ID, "configId": config_id, "value": value }),
    )
}

fn config_result(config_options: Vec<Value>) -> Value {
    answer(
        "session/set_config_option",
        json!({ "configOptions": config_options }),
    )
}

/// Kiro's `session/new` result, recorded from 2.27.0 and trimmed to what T3 reads.
fn session_setup(config_options: Vec<Value>) -> Value {
    json!({
        "_meta": {
            "schemaVersion": "1.0.0", "id": SESSION_ID, "agentMode": "vibe", "source": "local",
        },
        "sessionId": SESSION_ID,
        "modes": {
            "currentModeId": "vibe",
            "availableModes": [
                { "id": "vibe", "name": "Default" },
                { "id": "spec", "name": "Spec" },
                { "id": "plan", "name": "Plan" },
            ],
        },
        "configOptions": config_options,
    })
}

/// Kiro advertises `sessionCapabilities.close`, so T3 closes the session on teardown.
fn close_session() -> Vec<Value> {
    vec![
        outbound("session/close", json!({ "sessionId": SESSION_ID })),
        answer("session/close", json!({})),
    ]
}

fn turn_prompt() -> Value {
    outbound(
        "session/prompt",
        json!({ "sessionId": SESSION_ID, "prompt": "<any>" }),
    )
}

fn end_turn() -> Value {
    answer("session/prompt", json!({ "stopReason": "end_turn" }))
}

fn new_session(initialize: Value, config_options: Vec<Value>) -> Vec<Value> {
    vec![
        outbound("initialize", json!("<any>")),
        answer("initialize", initialize),
        outbound(
            "session/new",
            json!({ "cwd": "<workspace>", "mcpServers": "<any>" }),
        ),
        kiro_notification(
            "_kiro/mcp/status",
            json!({ "sessionId": SESSION_ID, "servers": [] }),
        ),
        kiro_notification(
            "_kiro/sessions/changed",
            json!({ "upserted": [], "deleted": [] }),
        ),
        answer("session/new", session_setup(config_options)),
    ]
}

/// `openSessionFrames`; `config_options` come before the autopilot option.
fn open_session_frames(config_options: Vec<Value>) -> Vec<Value> {
    let with_autopilot = |value| [config_options.clone(), vec![autopilot_option(value)]].concat();
    let mut frames = new_session(kiro_v3_initialize(), with_autopilot("on"));
    // Supervised threads run Kiro with Autopilot off, its native ask-first posture.
    frames.push(set_config("autopilot", "off"));
    frames.push(config_result(with_autopilot("off")));
    frames
}

struct KiroScript {
    script: WireScript,
    services: WireServices,
    session: WireSession,
}

/// `runKiroScript` up to its `drive`.
async fn open_kiro(
    script: WireScript,
    runtime_mode: &str,
    model: &str,
    options: Selected<'_>,
    test_hooks: Option<AcpAdapterV2TestHooks>,
) -> KiroScript {
    let services = WireServices::make();
    let agent = script.clone();
    let adapter = make_kiro_adapter_v2(
        KiroAdapterV2Options {
            instance_id: "instance".to_owned(),
            settings: KiroSettings {
                enabled: true,
                ..KiroSettings::default()
            },
            environment: HashMap::new(),
            self_invocation: SelfInvocation {
                command: "t3".to_owned(),
                entrypoint: None,
            },
            native_logging: None,
            default_model: None,
            make_runtime: Some(Arc::new(move |input: KiroRuntimeInput| {
                assert_eq!(
                    input.client_capabilities.as_ref().unwrap()["_meta"],
                    json!({ "kiro": { "hooks": { "enabled": true, "v2": true } } })
                );
                let runtime = agent.runtime(input) as AcpRuntimeRef;
                std::future::ready(Ok(runtime)).boxed()
            })),
            assert_complete: None,
            test_hooks,
        },
        services.services.clone(),
        Arc::new(|_| panic!("the script replaces the launch")),
    )
    .await;
    let session = WireSession::open(&adapter, runtime_mode, selection(model, options), None)
        .await
        .unwrap();
    KiroScript {
        script,
        services,
        session,
    }
}

impl KiroScript {
    /// Runs turn `ordinal` to its end.
    async fn turn(&mut self, ordinal: u64, model: &str, options: Selected<'_>) -> Vec<Value> {
        self.session.start(ordinal, selection(model, options)).await;
        self.session.collect_turn().await
    }

    async fn completes(&mut self, ordinal: u64, model: &str, options: Selected<'_>) {
        let turn = self.turn(ordinal, model, options).await;
        assert_eq!(terminal_status(&turn), "completed", "turn {ordinal}");
    }

    /// The end of the TypeScript scope; every scripted frame must be used.
    async fn close(self) {
        self.session.close(&self.script).await;
    }
}

fn terminal_status(turn: &[Value]) -> &Value {
    &turn.last().unwrap()["status"]
}

/// Runs turns of the script on a supervised thread that starts on the first one's selection.
async fn completes_turns(frames: Vec<Value>, turns: &[(&str, Selected<'_>)]) {
    let (model, options) = turns[0];
    let script = WireScript::new(frames);
    let mut kiro = open_kiro(script, "approval-required", model, options, None).await;
    for (ordinal, (model, options)) in (1..).zip(turns) {
        kiro.completes(ordinal, model, options).await;
    }
    kiro.close().await;
}

// KiroAdapterV2.test.ts:483 "opens a session and refuses compaction on a deployment with no Kiro
// extensions"
#[tokio::test]
async fn refuses_compaction_on_a_deployment_with_no_kiro_extensions() {
    // No autopilot option advertised, so T3 sends no config write.
    let mut frames = new_session(kiro_v3_initialize_without_extensions(), vec![mode_option()]);
    frames.extend([
        turn_prompt(),
        update(json!({
            "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": "ok" },
        })),
        end_turn(),
    ]);
    let script = WireScript::new(frames);
    let mut kiro = open_kiro(script, "approval-required", "default", &[], None).await;
    kiro.completes(1, "default", &[]).await;
    // `_kiro/session/compact` is not advertised, so T3 must not send it.
    let mut compact = kiro.session.turn(2, selection("default", &[]));
    "/compact".clone_into(&mut compact.message.text);
    let compacted = kiro.session.runtime.compact_thread(compact).unwrap();
    let ProviderAdapterV2Error::TurnStart { cause, .. } = soon(compacted).await.unwrap_err() else {
        panic!("compaction must be refused as a turn start");
    };
    assert_eq!(cause.unwrap()["_tag"], "ProviderCompactionUnsupportedError");
    kiro.close().await;
}

// KiroAdapterV2.test.ts:515 "switches back to Kiro's default model after a named one"
#[tokio::test]
async fn switches_back_to_kiros_default_model_after_a_named_one() {
    let options = |model| vec![mode_option(), model_option(model), autopilot_option("off")];
    let mut frames = open_session_frames(vec![mode_option(), model_option("auto")]);
    frames.extend([
        // The session already runs `auto`, so the first default turn sends no write.
        turn_prompt(),
        end_turn(),
        set_config("model", "claude-sonnet"),
        config_result(options("claude-sonnet")),
        turn_prompt(),
        end_turn(),
        // "Kiro default" is Kiro's `auto`, so the session leaves the named model.
        set_config("model", "auto"),
        config_result(options("auto")),
        turn_prompt(),
        end_turn(),
    ]);
    frames.extend(close_session());
    completes_turns(
        frames,
        &[("default", &[]), ("claude-sonnet", &[]), ("default", &[])],
    )
    .await;
}

const OPUS: &str = "claude-opus-5.5";

// KiroAdapterV2.test.ts:563 "sets the thread's effort once the model write advertises it, and after
// a switch"
#[tokio::test]
async fn sets_the_threads_effort_once_the_model_write_advertises_it_and_after_a_switch() {
    let options = |autopilot, effort| {
        vec![
            mode_option(),
            kiro_model_option(OPUS),
            autopilot_option(autopilot),
            effort_option(effort, CLAUDE_EFFORT_LEVELS),
        ]
    };
    // On `auto` Kiro offers no effort option.
    let mut frames = new_session(
        kiro_v3_initialize(),
        vec![
            mode_option(),
            kiro_model_option("auto"),
            autopilot_option("on"),
        ],
    );
    frames.extend([
        // Turn 1: the model write's result is the first to advertise effort, at the model's
        // default, so the chosen level goes out after it.
        set_config("model", OPUS),
        config_result(options("on", "medium")),
        set_config("effortLevel", "high"),
        config_result(options("on", "high")),
        set_config("autopilot", "off"),
        config_result(options("off", "high")),
        turn_prompt(),
        end_turn(),
        // Turn 2: same model and effort, so nothing is written.
        turn_prompt(),
        end_turn(),
        // Turn 3: a model without effort drops the option; no effort write.
        set_config("model", "claude-sonnet-4.5"),
        config_result(vec![
            mode_option(),
            kiro_model_option("claude-sonnet-4.5"),
            autopilot_option("off"),
        ]),
        turn_prompt(),
        end_turn(),
        // Turn 4: back on an effort model, Kiro starts at its default again.
        set_config("model", OPUS),
        config_result(options("off", "medium")),
        set_config("effortLevel", "high"),
        config_result(options("off", "high")),
        turn_prompt(),
        end_turn(),
    ]);
    frames.extend(close_session());
    let high: Selected = &[("reasoningEffort", "high")];
    completes_turns(
        frames,
        &[
            (OPUS, high),
            (OPUS, high),
            ("claude-sonnet-4.5", high),
            (OPUS, high),
        ],
    )
    .await;
}

// KiroAdapterV2.test.ts:644 "waits for Kiro to advertise the model before setting its effort"
#[tokio::test]
async fn waits_for_kiro_to_advertise_the_model_before_setting_its_effort() {
    let options = |effort, autopilot| {
        vec![
            mode_option(),
            kiro_model_option(OPUS),
            effort_option(effort, CLAUDE_EFFORT_LEVELS),
            autopilot_option(autopilot),
        ]
    };
    // Kiro 2.27.0 leaves `model` out of `session/new`.
    let bare = || vec![mode_option(), autopilot_option("on")];
    let mut frames = new_session(kiro_v3_initialize(), bare());
    frames.extend([
        // Written before Kiro advertised anything: the result carries neither the model nor its
        // effort, and an effort write now would be ignored.
        set_config("model", OPUS),
        config_result(bare()),
        update(json!({
            "sessionUpdate": "config_option_update",
            "configOptions": options("medium", "on"),
        })),
        set_config("effortLevel", "high"),
        config_result(options("high", "on")),
        set_config("autopilot", "off"),
        config_result(options("high", "off")),
        turn_prompt(),
        end_turn(),
    ]);
    frames.extend(close_session());
    completes_turns(frames, &[(OPUS, &[("reasoningEffort", "high")])]).await;
}

// KiroAdapterV2.test.ts:694 "never sends an effort level the model does not offer"
#[tokio::test]
async fn never_sends_an_effort_level_the_model_does_not_offer() {
    const OPUS_4_6: &str = "claude-opus-4.6";
    let options = |autopilot, effort| {
        vec![
            mode_option(),
            kiro_model_option(OPUS_4_6),
            autopilot_option(autopilot),
            effort_option(effort, CLAUDE_4_6_EFFORT_LEVELS),
        ]
    };
    let mut frames = new_session(
        kiro_v3_initialize(),
        vec![
            mode_option(),
            kiro_model_option("auto"),
            autopilot_option("on"),
        ],
    );
    frames.extend([
        // Turn 1 asks for xhigh, which Opus 4.6 does not offer: no effort write, and the turn runs
        // at Kiro's default.
        set_config("model", OPUS_4_6),
        config_result(options("on", "high")),
        set_config("autopilot", "off"),
        config_result(options("off", "high")),
        turn_prompt(),
        end_turn(),
        // Turn 2 picks max, which it offers.
        set_config("effortLevel", "max"),
        config_result(options("off", "max")),
        turn_prompt(),
        end_turn(),
    ]);
    frames.extend(close_session());
    completes_turns(
        frames,
        &[
            (OPUS_4_6, &[("reasoningEffort", "xhigh")]),
            (OPUS_4_6, &[("reasoningEffort", "max")]),
        ],
    )
    .await;
}

// The bound of `awaitModelAdvert`, which no TypeScript case reaches.
#[tokio::test]
async fn keeps_kiros_effort_when_the_model_is_never_advertised() {
    let services = WireServices::make();
    let runtime = scripted_runtime(vec![
        outbound("session/set_config_option", json!("<any>")),
        config_result(vec![mode_option(), autopilot_option("on")]),
    ]);
    let host = services.services.host.clone();
    let chosen = selection(OPUS, &[("reasoningEffort", "high")]);
    let default_model: KiroDefaultModel =
        Arc::new(|| std::future::ready("auto".to_owned()).boxed());
    let applied = apply_kiro_model(&runtime, &chosen, &default_model, false)
        .await
        .unwrap();
    assert_eq!(applied.as_deref(), Some(OPUS));
    let effort = apply_kiro_effort(&runtime, &chosen, applied.as_deref(), &host);
    let (written, ()) = futures::join!(effort, services.advance(Duration::from_secs(2)));
    written.unwrap();
    assert!(
        format!("{:?}", services.host.logs)
            .contains("Kiro did not advertise the model's reasoning effort")
    );
}

// KiroAdapterV2.test.ts:750 "answers a stale 'this session' approval with Kiro's allow_once"
#[tokio::test]
async fn answers_a_stale_this_session_approval_with_kiros_allow_once() {
    let mut frames = open_session_frames(vec![mode_option()]);
    frames.extend([
        turn_prompt(),
        json!({
            "type": "emit_inbound",
            "label": "session/request_permission",
            "frame": {
                "kind": "request",
                "method": "session/request_permission",
                // Kiro 2.27's options for a write (kiro_supervised_transcript.ndjson).
                "params": {
                    "sessionId": SESSION_ID,
                    "toolCall": { "toolCallId": "call-1", "title": "Write File", "kind": "edit" },
                    "options": [
                        { "optionId": "accept", "name": "Allow", "kind": "allow_once" },
                        { "optionId": "always-accept", "name": "Always allow", "kind": "allow_always" },
                        { "optionId": "reject", "name": "Deny", "kind": "reject_once" },
                    ],
                },
            },
        }),
        // The card offered no "this session" choice, so the answer is one-time rather than Kiro's
        // workspace-wide `allow_always`.
        json!({
            "type": "expect_outbound",
            "label": "session/request_permission.result",
            "frame": {
                "kind": "response",
                "method": "session/request_permission",
                "result": { "outcome": { "outcome": "selected", "optionId": "accept" } },
            },
        }),
        end_turn(),
    ]);
    frames.extend(close_session());
    let script = WireScript::new(frames);
    let mut kiro = open_kiro(script, "approval-required", "default", &[], None).await;
    kiro.session.start(1, selection("default", &[])).await;
    let asked = kiro
        .session
        .until(|event| {
            event["type"] == "runtime_request.updated"
                && event["runtimeRequest"]["status"] == "pending"
        })
        .await;
    let response = serde_json::from_value::<ProviderAdapterV2RuntimeRequestResponseInput>(json!({
        "requestId": asked.last().unwrap()["runtimeRequest"]["id"],
        "decision": "acceptForSession",
    }))
    .unwrap();
    soon(kiro.session.runtime.respond_to_runtime_request(response))
        .await
        .unwrap();
    assert_eq!(
        terminal_status(&kiro.session.collect_turn().await),
        "completed"
    );
    kiro.close().await;
}

// KiroAdapterV2.test.ts:811 "sends a model Kiro does not list, and fails with Kiro's own message"
#[tokio::test]
async fn sends_a_model_kiro_does_not_list_and_fails_with_kiros_own_message() {
    let options = |model, autopilot| {
        vec![
            mode_option(),
            model_option(model),
            autopilot_option(autopilot),
        ]
    };
    // Kiro has already listed its models, without the thread's custom one.
    let mut frames = new_session(kiro_v3_initialize(), options("auto", "on"));
    frames.extend([
        // Shapes from kiro-cli 2.27.0, probed live with this id: Kiro takes the write and fails the
        // prompt.
        set_config("model", "claude-opus-9"),
        config_result(options("claude-opus-9", "on")),
        set_config("autopilot", "off"),
        config_result(options("claude-opus-9", "off")),
        turn_prompt(),
        json!({
            "type": "emit_inbound",
            "label": "session/prompt.error",
            "frame": {
                "kind": "response",
                "method": "session/prompt",
                "error": {
                    "code": -32000,
                    "message": "The model 'claude-opus-9' is not available. Please select a different model and try again.",
                    "data": { "errorType": "InvalidModelError", "retryErrorType": "CLIENT_ERROR" },
                },
            },
        }),
    ]);
    frames.extend(close_session());
    let script = WireScript::new(frames);
    let mut kiro = open_kiro(script, "approval-required", "claude-opus-9", &[], None).await;
    let turn = kiro.turn(1, "claude-opus-9", &[]).await;
    assert_eq!(terminal_status(&turn), "failed");
    let message = turn.last().unwrap()["failure"]["message"].clone();
    assert!(
        message
            .as_str()
            .unwrap()
            .contains("'claude-opus-9' is not available"),
        "{message}"
    );
    kiro.close().await;
}

/// With a user agent from `~/.kiro/agents` whose config sets `"model": "claude-sonnet-4.5"`.
fn agent_mode_option(current: &str) -> Value {
    let options = [mode_options(), vec![option("reviewer", "reviewer")]].concat();
    select_option("mode", Some("mode"), current, options)
}

fn agent_options(agent: &str, model: &str, autopilot: &str) -> Vec<Value> {
    vec![
        agent_mode_option(agent),
        kiro_model_option(model),
        autopilot_option(autopilot),
    ]
}

// KiroAdapterV2.test.ts:871 "selects the thread's agent before its model, which the agent would
// replace"
#[tokio::test]
async fn selects_the_threads_agent_before_its_model() {
    let mut frames = new_session(kiro_v3_initialize(), agent_options("vibe", "auto", "on"));
    frames.extend([
        // Shapes from kiro-cli 2.27.0, probed live: switching to an agent runs the agent's own
        // model.
        set_config("mode", "reviewer"),
        config_result(agent_options("reviewer", "claude-sonnet-4.5", "on")),
        set_config("model", OPUS),
        config_result(agent_options("reviewer", OPUS, "on")),
        set_config("autopilot", "off"),
        config_result(agent_options("reviewer", OPUS, "off")),
        turn_prompt(),
        end_turn(),
        // Turn 2 picks Spec; its model is the thread's again.
        set_config("mode", "spec"),
        config_result(agent_options("spec", OPUS, "off")),
        turn_prompt(),
        end_turn(),
    ]);
    frames.extend(close_session());
    completes_turns(
        frames,
        &[(OPUS, &[("mode", "reviewer")]), (OPUS, &[("mode", "spec")])],
    )
    .await;
}

// KiroAdapterV2.test.ts:927 "puts Kiro default back after an agent switch moved the session off it"
#[tokio::test]
async fn puts_kiro_default_back_after_an_agent_switch_moved_the_session_off_it() {
    // A new session has not advertised `model` yet.
    let mut frames = new_session(
        kiro_v3_initialize(),
        vec![agent_mode_option("vibe"), autopilot_option("on")],
    );
    frames.extend([
        set_config("mode", "reviewer"),
        config_result(agent_options("reviewer", "claude-sonnet-4.5", "on")),
        set_config("model", "auto"),
        config_result(agent_options("reviewer", "auto", "on")),
        set_config("autopilot", "off"),
        config_result(agent_options("reviewer", "auto", "off")),
        turn_prompt(),
        end_turn(),
    ]);
    frames.extend(close_session());
    completes_turns(frames, &[("default", &[("mode", "reviewer")])]).await;
}

// KiroAdapterV2.test.ts:963 "keeps the session's agent when the thread's agent no longer exists"
#[tokio::test]
async fn keeps_the_sessions_agent_when_the_threads_agent_no_longer_exists() {
    // No `mode` write: the replay agent fails on any frame not scripted here.
    let mut frames = new_session(kiro_v3_initialize(), agent_options("vibe", "auto", "on"));
    frames.extend([
        set_config("autopilot", "off"),
        config_result(agent_options("vibe", "auto", "off")),
        turn_prompt(),
        end_turn(),
    ]);
    frames.extend(close_session());
    completes_turns(frames, &[("default", &[("mode", "deleted-agent")])]).await;
}

fn kiro_info(label: &str, kiro: Value) -> Value {
    let info = json!({ "sessionUpdate": "session_info_update", "_meta": { "kiro": kiro } });
    labelled(label, update(info))
}

// Shapes recorded from Kiro 2.27 (fixtures/queued_turn/kiro_transcript.ndjson).
fn message_id_echo() -> Value {
    kiro_info(
        "message-id",
        json!({ "userMessageId": "message-2", "kind": "user_message_id_assigned" }),
    )
}

fn turn_start() -> Value {
    kiro_info(
        "turn-start",
        json!({ "turnStart": true, "kind": "turn_start", "messageId": "message-2-turn-start" }),
    )
}

fn focus() -> Value {
    kiro_info(
        "focus",
        json!({
            "focus": { "status": "in_progress" },
            "kind": "focus_update",
            "status": "in_progress",
        }),
    )
}

fn cancel() -> Value {
    json!({
        "type": "expect_outbound",
        "label": "session/cancel",
        "frame": {
            "kind": "notification",
            "method": "session/cancel",
            "params": { "sessionId": SESSION_ID },
        },
    })
}

fn cancelled() -> Value {
    answer("session/prompt", json!({ "stopReason": "cancelled" }))
}

type Stop = tokio::task::JoinHandle<Result<(), ProviderAdapterV2Error>>;

/// `earlyStop` up to its `drive`: a turn whose Stop, pressed as soon as it runs, holds its cancel.
/// The clock moves only where a test advances it, so the 2 s bound releases a cancel nowhere else.
async fn early_stop(frames: Vec<Value>, gate: &WireGate) -> (KiroScript, Stop) {
    let mut entries = open_session_frames(vec![mode_option()]);
    entries.push(turn_prompt());
    entries.extend(frames);
    entries.extend(close_session());
    let held = AcpDeferred::new();
    let hooks = AcpAdapterV2TestHooks {
        on_cancel_held: {
            let held = held.clone();
            Some(Arc::new(move || {
                held.succeed(());
                std::future::ready(()).boxed()
            }))
        },
        ..AcpAdapterV2TestHooks::default()
    };
    let script = WireScript::gated(entries, gate.clone());
    let mut kiro = open_kiro(script, "approval-required", "default", &[], Some(hooks)).await;
    kiro.session.start(1, selection("default", &[])).await;
    let running = kiro
        .session
        .until(|event| {
            event["type"] == "provider_turn.updated" && event["providerTurn"]["status"] == "running"
        })
        .await;
    let interrupt = kiro.session.interrupt(
        running.last().unwrap()["providerTurn"]["id"]
            .as_str()
            .unwrap(),
    );
    let runtime = Arc::clone(&kiro.session.runtime);
    let stop = tokio::spawn(async move { runtime.interrupt_turn(interrupt).await });
    soon(held.wait()).await;
    (kiro, stop)
}

async fn assert_stopped(mut kiro: KiroScript) {
    assert_eq!(
        terminal_status(&kiro.session.collect_turn().await),
        "interrupted"
    );
    kiro.close().await;
}

/// `releaseInOrder`: lets Kiro's frames through one gate at a time. No cancel may go out before the
/// last gate's frame, and Stop must succeed.
async fn release_in_order(gates: &[&str], expect_cancel: bool, frames: Vec<Value>) {
    let gate = WireGate::new(gates);
    let (kiro, stop) = early_stop(frames, &gate).await;
    for (index, label) in gates.iter().enumerate() {
        gate.release(label);
        let Some(next) = gates.get(index + 1) else {
            continue;
        };
        gate.wait_for_reached(next).await;
        assert!(
            !kiro.script.cancel_sent.is_done(),
            "Stop must still hold its cancel after {label}"
        );
    }
    soon(stop).await.unwrap().unwrap();
    assert_eq!(kiro.script.cancel_sent.is_done(), expect_cancel);
    assert_stopped(kiro).await;
}

// KiroAdapterV2.test.ts:1124 "holds Stop past Kiro's message-id echo until its turn_start"
#[tokio::test]
async fn holds_stop_past_kiros_message_id_echo_until_its_turn_start() {
    release_in_order(
        &["message-id", "turn-start"],
        true,
        vec![
            message_id_echo(),
            focus(),
            turn_start(),
            cancel(),
            cancelled(),
        ],
    )
    .await;
}

// KiroAdapterV2.test.ts:1142 "does not take the previous prompt's late context usage as the start"
#[tokio::test]
async fn does_not_take_the_previous_prompts_late_context_usage_as_the_start() {
    // Kiro reports the finished prompt's context usage after answering it, so it can arrive once the
    // next `session/prompt` went out.
    let usage = kiro_info(
        "previous-context-usage",
        json!({
            "contextUsage": { "usagePercentage": 8.8 },
            "kind": "context_usage",
            "usagePercentage": 8.8,
        }),
    );
    release_in_order(
        &["previous-context-usage", "turn-start"],
        true,
        vec![usage, turn_start(), cancel(), cancelled()],
    )
    .await;
}

// KiroAdapterV2.test.ts:1161 "does not take Kiro's background cloud-config fetch as the start"
#[tokio::test]
async fn does_not_take_kiros_background_cloud_config_fetch_as_the_start() {
    let fetch = update(json!({
        "sessionUpdate": "tool_call",
        "toolCallId": "tooluse_cloud_config",
        "title": "Fetching your cloud config",
        "kind": "other",
        "status": "in_progress",
        "_meta": { "kiro": { "toolId": "fetch_cloud_config" } },
    }));
    let fetched = update(json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "tooluse_cloud_config",
        "status": "completed",
        "rawOutput": { "kind": "upToDate" },
    }));
    release_in_order(
        &["cloud-config", "cloud-config-done", "turn-start"],
        true,
        vec![
            labelled("cloud-config", fetch),
            message_id_echo(),
            labelled("cloud-config-done", fetched),
            turn_start(),
            cancel(),
            cancelled(),
        ],
    )
    .await;
}

// KiroAdapterV2.test.ts:1197 "cancels on Kiro's first reply text when it sends no turn_start"
#[tokio::test]
async fn cancels_on_kiros_first_reply_text_when_it_sends_no_turn_start() {
    let reply = update(json!({
        "sessionUpdate": "agent_message_chunk",
        "content": { "type": "text", "text": "On it" },
    }));
    release_in_order(
        &["message-id", "reply"],
        true,
        vec![
            message_id_echo(),
            labelled("reply", reply),
            cancel(),
            cancelled(),
        ],
    )
    .await;
}

// KiroAdapterV2.test.ts:1216 "cancels 2 s after the prompt when Kiro shows nothing but the echo"
#[tokio::test]
async fn cancels_two_seconds_after_the_prompt_when_kiro_shows_nothing_but_the_echo() {
    let gate = WireGate::new(&["message-id", "focus"]);
    let frames = vec![message_id_echo(), focus(), cancel(), cancelled()];
    let (kiro, stop) = early_stop(frames, &gate).await;
    gate.release("message-id");
    gate.wait_for_reached("focus").await;
    kiro.services.advance(Duration::from_millis(1999)).await;
    assert!(
        !kiro.script.cancel_sent.is_done(),
        "the echo must not release Stop"
    );
    kiro.services.advance(Duration::from_millis(1)).await;
    soon(kiro.script.cancel_sent.wait()).await;
    // Kiro acknowledges, and Stop still has its own time to see it.
    gate.release("focus");
    soon(stop).await.unwrap().unwrap();
    assert_stopped(kiro).await;
}

// KiroAdapterV2.test.ts:1244 "fails a Stop Kiro never acknowledges after the 10 s wait and keeps the
// turn"
#[tokio::test]
async fn fails_a_stop_kiro_never_acknowledges_after_the_ten_second_wait_and_keeps_the_turn() {
    // Kiro never starts the prompt and never answers it.
    let frames = vec![message_id_echo(), cancel()];
    let (mut kiro, stop) = early_stop(frames, &WireGate::default()).await;
    kiro.services.advance(Duration::from_secs(2)).await;
    soon(kiro.script.cancel_sent.wait()).await;
    // The acknowledgement wait gets its full 10 s after the cancel.
    kiro.services.advance(Duration::from_millis(9999)).await;
    assert!(
        !stop.is_finished(),
        "Stop must still wait for Kiro's answer"
    );
    kiro.services.advance(Duration::from_millis(1)).await;
    let error = soon(stop).await.unwrap().unwrap_err();
    assert_eq!(error.tag(), "ProviderAdapterInterruptTimeoutError");
    // Kiro may still be working, so the turn stays open for the user to Force stop.
    let sent = kiro.session.sent_events().await;
    assert!(sent.iter().all(|event| event["type"] != "turn.terminal"));
    kiro.close().await;
}

// KiroAdapterV2.test.ts:1263 "sends no cancel when Kiro finishes the prompt before starting it"
#[tokio::test]
async fn sends_no_cancel_when_kiro_finishes_the_prompt_before_starting_it() {
    release_in_order(&["session/prompt.result"], false, vec![end_turn()]).await;
}

// KiroAdapterV2.test.ts:1276 "shows T3's html_render as T3's tool with the page T3 published"
#[tokio::test]
async fn shows_t3s_html_render_as_t3s_tool_with_the_page_t3_published() {
    let tool_call_id = "tooluse_4N3LnlI9PRlphUtzdBQGDD";
    let args = json!({ "html": "<p>hi</p>", "title": "Probe", "height": 120 });
    let raw_input = json!({ "tool_id": "t3-code::html_render", "arguments": args });
    let meta = json!({ "kiro": { "serverName": "t3-code", "toolOrigin": "default" } });
    let page = HtmlRenderReference {
        attachment_id: "kiro-mcp-html-render-page".to_owned(),
        title: "Probe".to_owned(),
        height: 120.0,
        heights: None,
    };
    let mut frames = open_session_frames(vec![mode_option()]);
    frames.extend([
        turn_prompt(),
        update(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": tool_call_id,
            "title": "@t3-code/html_render",
            "kind": "other",
            "status": "pending",
            "rawInput": raw_input,
            "_meta": meta,
        })),
        update(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": tool_call_id,
            "status": "in_progress",
            "rawInput": raw_input,
            "_meta": meta,
        })),
        update(json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": tool_call_id,
            "status": "completed",
            "title": "@t3-code/html_render",
            "rawInput": raw_input,
            "rawOutput": { "response": "Rendered.", "imageBase64Urls": [], "message": "Rendered." },
            "content": [{ "type": "content", "content": { "type": "text", "text": "Rendered." } }],
            "_meta": meta,
        })),
        end_turn(),
    ]);
    frames.extend(close_session());
    let script = WireScript::new(frames);
    let mut kiro = open_kiro(script, "approval-required", "default", &[], None).await;
    // T3's MCP server records the page when Kiro calls html_render.
    kiro.services.mcp_sessions.record_html_render(
        kiro.session.thread_id(),
        "<p>hi</p>",
        None,
        "Probe",
        120.0,
        page.clone(),
    );
    let turn = kiro.turn(1, "default", &[]).await;
    let items: Vec<&Value> = turn
        .iter()
        .filter(|event| event["type"] == "turn_item.updated")
        .map(|event| &event["turnItem"])
        .filter(|item| {
            item["type"] == "dynamic_tool" && item["nativeItemRef"]["nativeId"] == tool_call_id
        })
        .collect();
    for item in &items {
        assert_eq!(item["toolName"], "t3-code.html_render");
    }
    let completed = items.last().unwrap();
    assert_eq!(completed["status"], "completed");
    assert_eq!(completed["input"], args);
    assert_eq!(
        html_render_from_tool_item(completed["toolName"].as_str(), completed.get("output")),
        Some(page)
    );
    kiro.close().await;
}

/// `fixtures/kiro_unknown_model/kiro_transcript.ndjson`, recorded live from Kiro 2.27.0 with the
/// thread on a model id the account lacks.
const UNKNOWN_MODEL: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../apps/server/src/orchestration-v2/testkit/fixtures/kiro_unknown_model/kiro_transcript.ndjson"
));

// KiroAdapterV2.test.ts:1359 "fails the turn with Kiro's own unavailable-model message"
#[tokio::test]
async fn fails_the_turn_with_kiros_own_unavailable_model_message() {
    // Kiro has not advertised `model` yet, so T3 sends the id; Kiro accepts it and fails the prompt
    // with its own explanation.
    let mut frames = Vec::new();
    let mut session_id = Value::Null;
    for line in UNKNOWN_MODEL.lines().skip(1) {
        let mut entry: Value = serde_json::from_str(line).unwrap();
        let method = entry["frame"]["method"].clone();
        let request = entry["frame"]["kind"] == "request";
        if method == "session/new" && !request {
            session_id = entry["frame"]["result"]["sessionId"].clone();
        }
        // The runtime writes the rest of the handshake; `open_kiro` checks what Kiro's flavor adds.
        if request && (method == "session/prompt" || method == "initialize") {
            entry["frame"]["params"] = json!("<any>");
        }
        frames.push(entry);
        if method == "session/prompt" && !request {
            break;
        }
    }
    frames.extend([
        outbound("session/close", json!({ "sessionId": session_id })),
        answer("session/close", json!({})),
    ]);
    // As recorded: Kiro already runs on Autopilot, so T3 writes only the model.
    let script = WireScript::new(frames);
    let mut kiro = open_kiro(script, "full-access", "not-a-kiro-model", &[], None).await;
    let turn = kiro.turn(1, "not-a-kiro-model", &[]).await;
    assert_eq!(terminal_status(&turn), "failed");
    let failure = &turn.last().unwrap()["failure"];
    let message = failure["message"].as_str().unwrap();
    assert!(message.contains("not-a-kiro-model"), "{message}");
    assert!(message.contains("is not available"), "{message}");
    assert_eq!(failure["code"], "-32000");
    kiro.close().await;
}

fn scripted_runtime(frames: Vec<Value>) -> AcpRuntimeRef {
    let input = wire_input();
    WireScript::new(frames).runtime(input)
}

#[tokio::test]
async fn compacts_with_kiros_own_request() {
    let compact = kiro_compact_session();
    assert!((compact.supported)(&kiro_v3_initialize()));
    assert!(!(compact.supported)(
        &kiro_v3_initialize_without_extensions()
    ));
    let mut mixed = kiro_v3_initialize();
    mixed["agentCapabilities"]["_meta"]["kiro"]["extensionMethods"][0] = json!(1);
    assert!(!(compact.supported)(&mixed));

    let runtime = scripted_runtime(vec![
        outbound(KIRO_COMPACT_METHOD, json!({ "sessionId": "s" })),
        answer(KIRO_COMPACT_METHOD, json!({ "success": true })),
        outbound(KIRO_COMPACT_METHOD, json!({ "sessionId": "s" })),
        answer(KIRO_COMPACT_METHOD, json!({ "success": false })),
    ]);
    (compact.compact)(runtime.clone(), "s".to_owned())
        .await
        .unwrap();
    let error = (compact.compact)(runtime, "s".to_owned())
        .await
        .unwrap_err();
    assert_eq!(error.tag(), "AcpRequestError");
    assert_eq!(error.code, -32603);
    assert_eq!(
        error.error_message,
        "Kiro could not compact the conversation."
    );
    assert_eq!(error.method.as_deref(), Some(KIRO_COMPACT_METHOD));
    assert_eq!(error.data, Some(json!({ "success": false })));
}

#[tokio::test]
async fn queues_a_steer_and_reads_when_kiro_injected_it() {
    let steering = kiro_steering();
    let request = || {
        outbound(
            KIRO_STEER_METHOD,
            json!({ "sessionId": "s", "message": "Stop there" }),
        )
    };
    let runtime = scripted_runtime(vec![
        request(),
        answer(
            KIRO_STEER_METHOD,
            json!({ "queued": true, "messageId": "steer-1" }),
        ),
        request(),
        answer(KIRO_STEER_METHOD, json!({ "queued": false })),
    ]);
    let send = || {
        (steering.send)(AcpSteerSendInput {
            runtime: runtime.clone(),
            session_id: "s".to_owned(),
            text: "Stop there".to_owned(),
            images: Vec::new(),
        })
    };
    assert_eq!(send().await.unwrap().as_deref(), Some("steer-1"));
    let error = send().await.unwrap_err();
    assert_eq!(error.code, -32603);
    assert_eq!(
        error.error_message,
        "Kiro did not queue the steering message."
    );

    let injected = steering.injected_steer_id.unwrap();
    let read = |kiro: Value| injected(&kiro_info("info", kiro)["frame"]["params"]);
    assert_eq!(
        read(json!({ "kind": "steering_injected", "messageId": "steer-1" })).as_deref(),
        Some("steer-1")
    );
    assert_eq!(
        read(json!({ "kind": "turn_start", "messageId": "steer-1" })),
        None
    );
}

#[test]
fn forks_at_the_message_id_kiro_assigned_a_prompt() {
    let fork = kiro_fork_from_turn();
    assert!((fork.supported)(&kiro_v3_initialize()));
    assert!(!(fork.supported)(&kiro_v3_initialize_without_extensions()));
    let read = |entry: Value| (fork.native_turn_id)(&entry["frame"]["params"]);
    assert_eq!(read(message_id_echo()).as_deref(), Some("message-2"));
    assert_eq!(read(turn_start()), None);
    assert_eq!(
        (fork.fork_meta)("message-2"),
        json!({ "kiro": { "messageId": "message-2" } })
    );
}

#[test]
fn adds_what_kiro_supports_to_the_acp_capabilities() {
    let (kiro, acp) = (
        kiro_provider_capabilities_v2(),
        acp_provider_capabilities_v2(),
    );
    assert_eq!(kiro["threads"]["canForkFromTurn"], true);
    assert_eq!(kiro["turns"]["supportsActiveSteering"], true);
    assert_eq!(kiro["turns"]["activeSteeringInterruptsTools"], false);
    assert_eq!(kiro["turns"]["activeSteeringAcceptsAttachments"], false);
    assert_eq!(kiro["subagents"]["supportsSubagents"], true);
    assert_eq!(
        kiro["threads"]["canReadThreadSnapshot"],
        acp["threads"]["canReadThreadSnapshot"]
    );
}

#[tokio::test]
async fn runs_a_whole_turn_through_the_adapter_of_a_driver_instance() {
    let mut frames = open_session_frames(vec![mode_option()]);
    let error = json!({ "code": -32000, "message": "The model is not available." });
    frames.extend(whole_turn_frames(SESSION_ID, &error));
    frames.extend(close_session());
    let script = WireScript::new(frames);
    let commands: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let mut adapter = acp_services("/test-home");
    adapter.session_runtime = {
        let (commands, layer) = (Arc::clone(&commands), script.layer());
        Arc::new(move |options| {
            commands.lock().unwrap().push(options.spawn.command.clone());
            layer(options)
        })
    };
    let (spawn, _) = recording_spawner(|launch| panic!("unexpected {launch:?}"));
    let env = KiroDriverEnv {
        adapter,
        snapshot: snapshot_services(spawn),
        working_directory: "/server".to_owned(),
    };
    let settings = KiroSettings {
        binary_path: "/opt/kiro-cli".to_owned(),
        ..KiroSettings::default()
    };
    let input = ProviderDriverCreateInput {
        enabled: false,
        ..create_input("instance", settings)
    };
    let (instance, _snapshot) = create_kiro_provider_instance(input, env).await.unwrap();
    let adapter = &*instance.orchestration_adapter;
    let failure = run_whole_turn(adapter, &script, "default").await;
    assert_eq!(failure["code"], "-32000");
    assert_eq!(failure["message"], "The model is not available.");
    assert_eq!(*commands.lock().unwrap(), ["/opt/kiro-cli"]);
}
