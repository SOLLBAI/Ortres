#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::type_complexity
)]

//! `packages/provider-grok/src/server/adapter.test.ts` and
//! `apps/server/src/orchestration-v2/Adapters/GrokAdapterV2.test.ts`.

use std::collections::HashMap;
use std::sync::Mutex;

use ortres_shared::node_runtime::SelfInvocation;
use pretty_assertions::assert_eq;
use serde_json::Value;

use super::*;
use crate::provider_acp::server_adapter::acp_completed_turn_should_terminalize_tool::acp_completed_turn_should_terminalize_tool;
use crate::provider_acp::server_adapter::acp_model_selection_error::AcpSteerSendInput;
use crate::provider_acp::server_adapter::acp_runtime::AcpRuntimeRef;
use crate::provider_acp::server_adapter::acp_session_test_support::{RecordingRuntime, turn_input};
use crate::provider_acp::server_adapter::acp_wire_test_support::{
    WireScript, WireServices, WireSession, answer, outbound, selection, soon,
};
use crate::provider_adapter_input::{
    ProviderAdapterV2RuntimePolicy, ProviderAdapterV2RuntimeRequestResponseInput,
};
use crate::server_status::CommandResult;

fn options() -> GrokAdapterV2Options {
    GrokAdapterV2Options {
        instance_id: "instance".to_owned(),
        settings: GrokSettings {
            enabled: true,
            ..GrokSettings::default()
        },
        environment: HashMap::new(),
        host_platform: "darwin".to_owned(),
        self_invocation: SelfInvocation {
            command: "t3".to_owned(),
            entrypoint: None,
        },
        native_logging: None,
        continuation_requests: None,
        test_hooks: None,
        make_runtime: None,
        assert_complete: None,
    }
}

/// Answers `grok inspect --json` with `stdout`.
fn inspect(stdout: String) -> SpawnAndCollectFn {
    Arc::new(move |_, _, _, _| {
        let result = CommandResult {
            stdout: stdout.clone(),
            stderr: String::new(),
            code: 0,
        };
        Box::pin(std::future::ready(Ok(result)))
    })
}

fn no_launch() -> AcpSessionRuntimeLayer {
    Arc::new(|_| panic!("nothing launches Grok here"))
}

fn flavor() -> AcpSessionFlavor {
    let skill = json!({
        "name": "deploy",
        "description": "Deploy the app.",
        "source": { "type": "user", "path": "/home/ada/.grok/skills/deploy/SKILL.md" },
        "userInvocable": true,
    });
    let services = GrokFlavorServices {
        host: WireServices::make().host,
        home_directory: "/home/ada".to_owned(),
        spawn_and_collect: inspect(json!({ "skills": [skill] }).to_string()),
    };
    make_grok_acp_adapter_flavor(&options(), services, no_launch())
}

fn policy(value: Value) -> ProviderAdapterV2RuntimePolicy {
    let mut policy = json!({ "interactionMode": "default", "cwd": "/workspace" });
    for (key, value) in value.as_object().unwrap() {
        policy[key] = value.clone();
    }
    serde_json::from_value(policy).unwrap()
}

fn request_error(code: i64, message: &str) -> AcpError {
    AcpError {
        code,
        ..AcpError::invalid_params(message)
    }
}

// GrokAdapterV2.test.ts:93 "preserves Grok's rate-limit stop and distinguishes other prompt
// failures"
#[test]
fn preserves_groks_rate_limit_stop_and_distinguishes_other_prompt_failures() {
    let failure = flavor().prompt_failure.unwrap();
    let limit = failure(&request_error(
        X_AI_RATE_LIMITED_ERROR_CODE,
        "Grok usage limit reached. Try again later.",
    ));
    assert_eq!(limit.class, OrchestrationV2ProviderFailureClass::UsageLimit);
    let limit = json!(limit);
    assert_eq!(limit["code"], "-32003");
    assert_eq!(
        limit["message"],
        "Grok usage limit reached. Try again later."
    );
    assert_eq!(
        failure(&request_error(-32603, "Internal error")).class,
        OrchestrationV2ProviderFailureClass::ProviderError
    );
    assert_eq!(
        failure(&std::io::Error::other(
            "Rate limit mentioned in an ordinary error"
        ))
        .class,
        OrchestrationV2ProviderFailureClass::ProviderError
    );
}

fn tool_call(id: &str, title: &str, data: Value) -> AcpToolCallState {
    AcpToolCallState {
        tool_call_id: id.to_owned(),
        kind: None,
        title: Some(title.to_owned()),
        status: Some(crate::acp_tool_call::AcpToolCallStatus::InProgress),
        command: None,
        detail: None,
        data: data.as_object().unwrap().clone(),
    }
}

// GrokAdapterV2.test.ts:124 "terminalizes only foreground tools under the actual Grok flavor"
#[test]
fn terminalizes_only_foreground_tools_under_the_actual_grok_flavor() {
    let flavor = flavor();
    let foreground = tool_call(
        "foreground-1",
        "Terminal",
        json!({
            "rawInput": { "command": "true" },
            "rawOutput": { "type": "Bash", "exit_code": 0 },
        }),
    );
    let monitor = tool_call(
        "monitor-1",
        "Monitor",
        json!({
            "rawInput": { "variant": "Monitor", "command": "sleep 30" },
            "rawOutput": { "type": "Monitor", "taskId": "019f44b8-8e98-7c80-a40e-df1e26a5f9e3" },
        }),
    );
    let subagent = tool_call(
        "subagent-1",
        "Task",
        json!({
            "rawInput": {
                "description": "Inspect interrupt handling",
                "prompt": "Review the adapter.",
                "subagent_type": "generalPurpose",
            },
        }),
    );
    for (tool, terminalizes) in [(foreground, true), (monitor, false), (subagent, false)] {
        assert_eq!(
            acp_completed_turn_should_terminalize_tool(
                &tool,
                None,
                flavor.extract_background_task_id.as_ref(),
                flavor.extract_subagent_update.as_ref(),
            ),
            terminalizes,
            "{}",
            tool.tool_call_id
        );
    }
}

fn permission_request(kind: &str) -> Value {
    json!({
        "sessionId": "session-1",
        "options": [
            { "optionId": "allow-once", "name": "Allow once", "kind": "allow_once" },
            { "optionId": "allow-always", "name": "Allow always", "kind": "allow_always" },
            { "optionId": "reject-once", "name": "Reject", "kind": "reject_once" },
        ],
        "toolCall": { "toolCallId": "tool-1", "title": "Test tool", "kind": kind },
    })
}

// GrokAdapterV2.test.ts:172 "rejects mutating escalation under a non-interactive read-only
// policy" and :183 "auto-approves requests only when the resolved policy permits them"
#[test]
fn follows_the_resolved_permission_policy() {
    let read_only = policy(json!({
        "runtimeMode": "full-access",
        "approvalPolicy": "never",
        "sandboxPolicy": { "type": "readOnly" },
    }));
    let full = policy(json!({
        "runtimeMode": "full-access",
        "approvalPolicy": "never",
        "sandboxPolicy": { "type": "dangerFullAccess" },
    }));
    let asking = policy(json!({ "runtimeMode": "approval-required" }));
    for (policy, kind, expected) in [
        (&read_only, "execute", AcpPermissionDisposition::Deny),
        (&read_only, "edit", AcpPermissionDisposition::Deny),
        (&read_only, "read", AcpPermissionDisposition::Allow),
        (&full, "execute", AcpPermissionDisposition::Allow),
        (&asking, "edit", AcpPermissionDisposition::Ask),
        (&asking, "read", AcpPermissionDisposition::Allow),
    ] {
        assert_eq!(
            acp_permission_disposition(&acp_runtime_policy(policy), &permission_request(kind)),
            expected,
            "{policy:?} {kind}"
        );
    }
}

// GrokAdapterV2.test.ts:220 "leaves Auto prompts to the user unless an explicit policy launched
// Grok asking"
#[test]
fn leaves_auto_prompts_to_the_user_unless_an_explicit_policy_launched_grok_asking() {
    let disposition = flavor().permission_disposition.unwrap();
    let auto = policy(json!({ "runtimeMode": "auto" }));
    let read_only = policy(json!({
        "runtimeMode": "auto",
        "approvalPolicy": "never",
        "sandboxPolicy": { "type": "readOnly" },
    }));
    let asking = policy(json!({ "runtimeMode": "approval-required" }));
    assert_eq!(
        disposition(&auto, &permission_request("read")),
        AcpPermissionDisposition::Ask
    );
    assert_eq!(
        disposition(&read_only, &permission_request("execute")),
        AcpPermissionDisposition::Deny
    );
    assert_eq!(
        disposition(&asking, &permission_request("edit")),
        AcpPermissionDisposition::Ask
    );
}

// GrokAdapterV2.test.ts:293 "launches %s threads with %s"
#[tokio::test]
async fn launches_threads_with_the_arguments_of_their_runtime_mode() {
    for (runtime_mode, args) in [
        (
            "approval-required",
            &["--permission-mode", "default", "agent", "stdio"][..],
        ),
        ("auto", &["--permission-mode", "auto", "agent", "stdio"]),
        ("full-access", &["agent", "--always-approve", "stdio"]),
    ] {
        let launches = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&launches);
        let layer: AcpSessionRuntimeLayer = Arc::new(move |options| {
            assert_eq!(options.interrupt_prompt_on_cancel, Some(false));
            recorded.lock().unwrap().push(options.spawn.args);
            std::future::ready(Err(AcpError::transport("spawn", "NotFound"))).boxed()
        });
        let services = WireServices::make();
        let adapter = make_grok_adapter_v2(
            options(),
            services.services.clone(),
            layer,
            "/home/ada".to_owned(),
            inspect(String::new()),
        )
        .await;
        let opened =
            WireSession::open(&adapter, runtime_mode, selection("grok-build", &[]), None).await;
        assert!(opened.is_err());
        assert_eq!(*launches.lock().unwrap(), [args], "{runtime_mode}");
    }
}

/// `grok-model-selection-agent.mjs`: Grok's model and effort wire contract (grok 1.0.41).
struct MockGrok {
    protocol: u64,
    rejected_effort: Option<&'static str>,
    model: String,
    effort: String,
}

const MODELS: [(&str, &[&str], &str); 2] = [
    ("grok-4.6", &["xhigh", "high", "medium", "low"], "xhigh"),
    ("grok-4.6-fast", &["high", "low"], "high"),
];

impl MockGrok {
    fn new(protocol: u64, rejected_effort: Option<&'static str>) -> Self {
        Self {
            protocol,
            rejected_effort,
            model: "grok-4.6".to_owned(),
            effort: "xhigh".to_owned(),
        }
    }

    fn config_options(&self) -> Value {
        let choices = |values: Vec<&str>| -> Vec<Value> {
            values
                .iter()
                .map(|value| json!({ "value": value, "name": value }))
                .collect()
        };
        let (_, efforts, _) = MODELS.iter().find(|model| model.0 == self.model).unwrap();
        json!([
            {
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": self.model,
                "options": choices(MODELS.iter().map(|model| model.0).collect()),
            },
            {
                "id": "reasoning_effort",
                "name": "Reasoning Effort",
                "category": "thought_level",
                "type": "select",
                "currentValue": self.effort,
                "options": choices(efforts.to_vec()),
            },
        ])
    }

    fn open_frames(&self) -> Vec<Value> {
        let models: Vec<Value> = MODELS
            .iter()
            .map(|(id, efforts, default_effort)| {
                let current = if *id == self.model {
                    &self.effort
                } else {
                    *default_effort
                };
                let efforts: Vec<Value> = efforts
                    .iter()
                    .map(|value| json!({ "id": value, "value": value, "label": value }))
                    .collect();
                json!({
                    "modelId": id,
                    "name": id,
                    "_meta": {
                        "supportsReasoningEffort": true,
                        "reasoningEffort": current,
                        "reasoningEfforts": efforts,
                    },
                })
            })
            .collect();
        vec![
            outbound("initialize", json!("<any>")),
            answer(
                "initialize",
                json!({
                    "protocolVersion": self.protocol,
                    "agentInfo": { "name": "grok", "version": "mock" },
                }),
            ),
            outbound("session/new", json!("<any>")),
            answer(
                "session/new",
                json!({
                    "sessionId": SESSION,
                    "models": { "currentModelId": self.model, "availableModels": models },
                    "configOptions": self.config_options(),
                }),
            ),
        ]
    }

    /// Whether Grok takes the switch.
    fn switch_to(&mut self, model: &str, effort: Option<&str>) -> bool {
        let (_, efforts, default_effort) = MODELS.iter().find(|known| known.0 == model).unwrap();
        if effort.is_some_and(|effort| {
            Some(effort) == self.rejected_effort || !efforts.contains(&effort)
        }) {
            return false;
        }
        if let Some(effort) = effort {
            effort.clone_into(&mut self.effort);
        } else if model != self.model {
            (*default_effort).clone_into(&mut self.effort);
        }
        model.clone_into(&mut self.model);
        true
    }

    /// The frames of one write, in the notation of `modelWrites`.
    fn write_frames(&mut self, write: &str) -> Vec<Value> {
        let (method, arguments) = write.split_once(' ').unwrap();
        let refusal = |method: &str, effort: &str| {
            json!({
                "type": "emit_inbound",
                "label": format!("{method}.error"),
                "frame": {
                    "kind": "response",
                    "method": method,
                    "error": {
                        "code": -32602,
                        "message": format!("Unsupported reasoning effort {effort}"),
                    },
                },
            })
        };
        if method == "set_model" {
            let (model, effort) = match arguments.split_once(" effort=") {
                Some((model, effort)) => (model, Some(effort)),
                None => (arguments, None),
            };
            let mut params = json!({ "sessionId": SESSION, "modelId": model });
            if let Some(effort) = effort {
                params["_meta"] = json!({ "reasoningEffort": effort });
            }
            let sent = outbound("session/set_model", params);
            if !self.switch_to(model, effort) {
                return vec![sent, refusal("session/set_model", effort.unwrap())];
            }
            let update = json!({
                "type": "emit_inbound",
                "label": "config_option_update",
                "frame": {
                    "kind": "notification",
                    "method": "session/update",
                    "params": {
                        "sessionId": SESSION,
                        "update": {
                            "sessionUpdate": "config_option_update",
                            "configOptions": self.config_options(),
                        },
                    },
                },
            });
            return vec![sent, answer("session/set_model", json!({})), update];
        }
        let method = "session/set_config_option";
        let (id, value) = arguments.split_once('=').unwrap();
        let sent = outbound(
            method,
            json!({ "sessionId": SESSION, "configId": id, "value": value }),
        );
        let model = self.model.clone();
        let taken = if id == "model" {
            self.switch_to(value, None)
        } else {
            self.switch_to(&model, Some(value))
        };
        let replied = if taken {
            answer(method, json!({ "configOptions": self.config_options() }))
        } else {
            refusal(method, value)
        };
        vec![sent, replied]
    }
}

const SESSION: &str = "grok-model-selection-session";

fn grok_selection(model: &str, effort: Option<&str>) -> ModelSelection {
    let options: Vec<(&str, &str)> = effort
        .iter()
        .map(|effort| ("reasoningEffort", *effort))
        .collect();
    selection(model, &options)
}

async fn grok_adapter(script: &WireScript, services: &WireServices) -> AcpAdapterV2 {
    let agent = script.clone();
    let options = GrokAdapterV2Options {
        make_runtime: Some(Arc::new(move |input: GrokRuntimeInput| {
            let runtime = agent.runtime(input) as AcpRuntimeRef;
            std::future::ready(Ok(runtime)).boxed()
        })),
        ..options()
    };
    make_grok_adapter_v2(
        options,
        services.services.clone(),
        no_launch(),
        "/home/ada".to_owned(),
        inspect(String::new()),
    )
    .await
}

/// Opens a Grok session on the first selection, then runs one turn per later selection on the
/// same live session. Grok expects exactly the writes of each step.
async fn expect_writes_per_selection(
    mut grok: MockGrok,
    steps: &[((&str, Option<&str>), &[&str])],
) {
    let mut frames = grok.open_frames();
    for (index, (_, writes)) in steps.iter().enumerate() {
        for write in *writes {
            frames.extend(grok.write_frames(write));
        }
        if index > 0 {
            frames.push(outbound("session/prompt", json!("<any>")));
            frames.push(answer(
                "session/prompt",
                json!({ "stopReason": "end_turn" }),
            ));
        }
    }
    let script = WireScript::new(frames);
    let services = WireServices::make();
    let adapter = grok_adapter(&script, &services).await;
    let ((model, effort), _) = steps[0];
    let first = grok_selection(model, effort);
    let mut session = WireSession::open(&adapter, "full-access", first, None)
        .await
        .unwrap();
    for (ordinal, ((model, effort), _)) in (1_u64..).zip(&steps[1..]) {
        session.start(ordinal, grok_selection(model, *effort)).await;
        let turn = session.collect_turn().await;
        assert_eq!(turn.last().unwrap()["status"], "completed");
    }
    session.close(&script).await;
}

// Grok's session starts at xhigh on grok-4.6. grok-4.6-fast offers only high and low, and resets
// to high when a switch carries no effort.

// adapter.test.ts:244 "protocol 1 carries the selected effort on session/set_model"
#[tokio::test]
async fn protocol_1_carries_the_selected_effort_on_set_model() {
    expect_writes_per_selection(
        MockGrok::new(1, None),
        &[
            (
                ("grok-4.6", Some("low")),
                &["set_model grok-4.6 effort=low"],
            ),
            (
                ("grok-4.6", Some("high")),
                &["set_model grok-4.6 effort=high"],
            ),
            (("grok-4.6", None), &[]),
            (
                ("grok-4.6", Some("high")),
                &["set_model grok-4.6 effort=high"],
            ),
            (
                ("grok-4.6-fast", Some("xhigh")),
                &["set_model grok-4.6-fast"],
            ),
            (
                ("grok-4.6", Some("low")),
                &["set_model grok-4.6 effort=low"],
            ),
        ],
    )
    .await;
}

// adapter.test.ts:257 "newer protocols write the session's own reasoning_effort option"
#[tokio::test]
async fn newer_protocols_write_the_sessions_own_reasoning_effort_option() {
    expect_writes_per_selection(
        MockGrok::new(2, None),
        &[
            (
                ("grok-4.6", Some("low")),
                &["set_config_option reasoning_effort=low"],
            ),
            (
                ("grok-4.6", Some("high")),
                &["set_config_option reasoning_effort=high"],
            ),
            (("grok-4.6", None), &[]),
            (("grok-4.6", Some("high")), &[]),
            (
                ("grok-4.6-fast", Some("xhigh")),
                &["set_config_option model=grok-4.6-fast"],
            ),
            (
                ("grok-4.6", Some("low")),
                &[
                    "set_config_option model=grok-4.6",
                    "set_config_option reasoning_effort=low",
                ],
            ),
        ],
    )
    .await;
}

// adapter.test.ts:270 "an effort Grok refuses keeps the model switch and opens the session"
#[tokio::test]
async fn an_effort_grok_refuses_keeps_the_model_switch_and_opens_the_session() {
    let refused = ("grok-4.6-fast", Some("low"));
    let writes: [(u64, &[&str]); 2] = [
        (
            1,
            &[
                "set_model grok-4.6-fast effort=low",
                "set_model grok-4.6-fast",
            ],
        ),
        (
            2,
            &[
                "set_config_option model=grok-4.6-fast",
                "set_config_option reasoning_effort=low",
            ],
        ),
    ];
    for (protocol, writes) in writes {
        expect_writes_per_selection(MockGrok::new(protocol, Some("low")), &[(refused, writes)])
            .await;
    }
}

// adapter.test.ts:293 "a steer reaches Grok as an interjection that carries its images"
#[tokio::test]
async fn a_steer_reaches_grok_as_an_interjection_that_carries_its_images() {
    let runtime = Arc::new(RecordingRuntime::default());
    for status in ["queued", "queued", "rejected"] {
        let reply: Result<Value, AcpError> = Ok(json!({ "result": { "status": status } }));
        runtime.calls.queue("request", reply);
    }
    let steering = flavor().steering.unwrap();
    let steer = |text: &str, images: Vec<Value>| {
        (steering.send)(AcpSteerSendInput {
            runtime: runtime.clone() as AcpRuntimeRef,
            session_id: "session-1".to_owned(),
            text: text.to_owned(),
            images,
        })
    };
    let image = json!({ "type": "image", "data": "aGk=", "mimeType": "image/png" });
    let delivered = steer("Look at this", vec![image.clone()]).await.unwrap();
    assert_eq!(delivered, None);
    steer("Text only", vec![]).await.unwrap();
    let request = |params: Value| {
        (
            "request",
            json!({ "method": "_x.ai/interject", "params": params }),
        )
    };
    assert_eq!(
        *runtime.sent.lock().unwrap(),
        [
            request(
                json!({ "sessionId": "session-1", "text": "Look at this", "content": [image] })
            ),
            request(json!({ "sessionId": "session-1", "text": "Text only" })),
        ]
    );
    let refused = steer("Late", vec![]).await.unwrap_err();
    assert_eq!(refused.tag(), "AcpRequestError");
}

// GrokAdapterV2.test.ts:387 "keeps x.ai multi-select questions live and returns all selected
// answers"
#[tokio::test]
async fn keeps_multi_select_questions_live_and_returns_all_selected_answers() {
    let question = "Which changes should be included?";
    let session_id = "grok-multi-select-session";
    let script = WireScript::new(vec![
        outbound("initialize", json!("<any>")),
        answer(
            "initialize",
            json!({
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": true,
                    "promptCapabilities": { "image": false },
                },
                "authMethods": [{ "id": "replay", "name": "Replay" }],
            }),
        ),
        outbound("session/new", json!("<any>")),
        answer(
            "session/new",
            json!({
                "sessionId": session_id,
                "models": {
                    "currentModelId": "grok-build",
                    "availableModels": [{ "modelId": "grok-build", "name": "Grok Build" }],
                },
            }),
        ),
        outbound("session/prompt", json!("<any>")),
        json!({
            "type": "emit_inbound",
            "label": "question",
            "frame": {
                "kind": "request",
                "method": "_x.ai/ask_user_question",
                "params": {
                    "method": "x.ai/ask_user_question",
                    "params": {
                        "sessionId": session_id,
                        "toolCallId": "grok-question",
                        "mode": "default",
                        "questions": [{
                            "id": "changes",
                            "question": question,
                            "multiSelect": true,
                            "options": [
                                { "label": "Tests", "description": "Cover behavior" },
                                { "label": "Docs", "description": "Explain usage" },
                            ],
                        }],
                    },
                },
            },
        }),
        json!({
            "type": "expect_outbound",
            "label": "selected answers",
            "frame": {
                "kind": "response",
                "method": "_x.ai/ask_user_question",
                "result": { "outcome": "accepted", "answers": { question: ["Tests", "Docs"] } },
            },
        }),
        answer("session/prompt", json!({ "stopReason": "end_turn" })),
    ]);
    let services = WireServices::make();
    let adapter = grok_adapter(&script, &services).await;
    let model = selection("grok-build", &[]);
    let mut session = WireSession::open(&adapter, "approval-required", model.clone(), None)
        .await
        .unwrap();
    session.start(1, model).await;
    let (mut asked, mut pending) = (None, None);
    while asked.is_none() || pending.is_none() {
        let event = session.next().await;
        if event["type"] == "turn_item.updated" && event["turnItem"]["type"] == "user_input_request"
        {
            asked = Some(event["turnItem"]["questions"][0].clone());
        } else if event["type"] == "runtime_request.updated" {
            pending = Some(event["runtimeRequest"].clone());
        }
    }
    assert_eq!(
        asked.unwrap(),
        json!({
            "id": "changes",
            "header": "Question",
            "question": question,
            "multiSelect": true,
            "options": [
                { "label": "Tests", "description": "Cover behavior" },
                { "label": "Docs", "description": "Explain usage" },
            ],
        })
    );
    let pending = pending.unwrap();
    assert_eq!(pending["kind"], "user_input");
    assert_eq!(pending["responseCapability"]["type"], "live");
    let response: ProviderAdapterV2RuntimeRequestResponseInput = serde_json::from_value(json!({
        "requestId": pending["id"],
        "answers": { "changes": ["Tests", "Docs"] },
    }))
    .unwrap();
    soon(session.runtime.respond_to_runtime_request(response))
        .await
        .unwrap();
    session.collect_turn().await;
    session.close(&script).await;
}

#[tokio::test]
async fn rewrites_only_a_leading_mention_of_a_listed_skill() {
    let rewrite = flavor().rewrite_user_text.unwrap();
    for (text, expected) in [
        ("$deploy ship it", "/deploy ship it"),
        ("$other ship it", "$other ship it"),
        ("ship $deploy", "ship $deploy"),
    ] {
        assert_eq!(rewrite(text.to_owned(), turn_input()).await, expected);
    }
}

#[test]
fn reads_the_default_context_window_of_the_instances_model() {
    let read = flavor().get_model_context_window.unwrap();
    let models = |window: Value| {
        json!({
            "currentModelId": "grok-4.6",
            "availableModels": [{
                "modelId": "grok-4.6",
                "name": "Grok 4.6",
                "_meta": { "totalContextTokens": window },
            }],
        })
    };
    let session = |initialize: Value, setup: Value| AcpSessionRuntimeStartResult {
        session_id: "session".to_owned(),
        initialize_result: initialize,
        session_setup_result: setup,
    };
    let chosen = selection("grok-4.6", &[]);
    let from_setup = session(json!({}), json!({ "models": models(json!(256_000)) }));
    assert_eq!(read(&chosen, &from_setup), Some(256_000));
    let from_initialize = session(
        json!({ "_meta": { "modelState": models(json!(128_000)) } }),
        json!({}),
    );
    assert_eq!(read(&chosen, &from_initialize), Some(128_000));
    for window in [json!(0), json!(1.5), json!("256000")] {
        let session = session(json!({}), json!({ "models": models(window) }));
        assert_eq!(read(&chosen, &session), None);
    }
    let other = ModelSelection {
        instance_id: "other".to_owned(),
        ..chosen
    };
    assert_eq!(read(&other, &from_setup), None);
}
