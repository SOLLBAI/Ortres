#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! `packages/provider-fx/src/server/adapter.test.ts` and
//! `apps/server/src/orchestration-v2/Adapters/FxAdapterV2.test.ts`.

use pretty_assertions::assert_eq;

use super::*;
use crate::provider_acp::server_adapter::acp_wire_test_support::{
    WORKSPACE, WireScript, WireServices, WireSession, answer, outbound, run_whole_turn, selection,
    whole_turn_frames,
};
use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_core::server_driver_snapshot_test_support::{
    acp_services, create_input, recorded, recording_spawner, snapshot_services,
};
use crate::provider_fx::server_driver::{FxDriverEnv, create_fx_provider_instance};

fn outcome(ok: bool, result: Option<&str>) -> Option<FxSubagentOutcome> {
    Some(FxSubagentOutcome {
        ok,
        result: result.map(str::to_owned),
    })
}

// adapter.test.ts:6 "preserves literal Unicode spelling ending in u%s"
fn preserves_literal_unicode_spelling(digits: &str) {
    for slashes in [1, 2] {
        let suffix = format!("{}u{digits}", "\\".repeat(slashes));
        let encoded = serde_json::to_string(&suffix).unwrap().len();
        let padding = "x".repeat(200 - "{\"ok\":true,\"result\":\"".len() - encoded + 2);
        let reply = format!("{padding}{suffix}4 more text");
        let whole = json!({ "ok": true, "result": reply }).to_string();
        assert_eq!(fx_subagent_outcome(&whole), outcome(true, Some(&reply)));
        assert_eq!(
            fx_subagent_outcome(&whole[..200]),
            outcome(true, Some(&format!("{padding}{suffix}…")))
        );
    }
}

#[test]
fn preserves_literal_unicode_spelling_ending_in_u() {
    preserves_literal_unicode_spelling("");
}

#[test]
fn preserves_literal_unicode_spelling_ending_in_u1() {
    preserves_literal_unicode_spelling("1");
}

#[test]
fn preserves_literal_unicode_spelling_ending_in_u12() {
    preserves_literal_unicode_spelling("12");
}

#[test]
fn preserves_literal_unicode_spelling_ending_in_u123() {
    preserves_literal_unicode_spelling("123");
}

// adapter.test.ts:22 "recovers incomplete Unicode escapes after %i literal backslashes"
fn recovers_incomplete_unicode_escapes(slashes: usize) {
    for digits in ["", "0", "00", "000"] {
        let prefix = format!("reply{}", "\\".repeat(slashes * 2));
        let text = format!("{{\"ok\":true,\"result\":\"{prefix}\\u{digits}");
        assert_eq!(
            fx_subagent_outcome(&text),
            outcome(true, Some(&format!("reply{}…", "\\".repeat(slashes))))
        );
    }
}

#[test]
fn recovers_incomplete_unicode_escapes_after_no_backslash() {
    recovers_incomplete_unicode_escapes(0);
}

#[test]
fn recovers_incomplete_unicode_escapes_after_one_backslash() {
    recovers_incomplete_unicode_escapes(1);
}

#[test]
fn recovers_incomplete_unicode_escapes_after_two_backslashes() {
    recovers_incomplete_unicode_escapes(2);
}

// adapter.test.ts:35 "retains existing normalization for %s", 5 rows
#[test]
fn retains_existing_normalization() {
    for (text, expected) in [
        (
            r#"{"ok":true,"result":"hello"#,
            outcome(true, Some("hello…")),
        ),
        (r#"{"ok":false,"result":null}"#, outcome(false, None)),
        (
            r#"{"ok":true,"result":"hello""#,
            outcome(true, Some("hello")),
        ),
        (r#"{"unexpected":"body"}"#, None),
        (r#"{"ok":true,"result":"\q"#, outcome(true, None)),
    ] {
        assert_eq!(fx_subagent_outcome(text), expected, "{text}");
    }
}

#[test]
fn marks_a_surrogate_pair_cut_in_half() {
    for cut in [r"\ud83d", r"\ud83d\ude", r"\ud83d\u"] {
        let text = format!("{{\"ok\":true,\"result\":\"hi {cut}");
        assert_eq!(
            fx_subagent_outcome(&text),
            outcome(true, Some("hi \u{fffd}…")),
            "{cut}"
        );
    }
}

fn subagent_tool(
    status: AcpToolCallStatus,
    raw_input: Value,
    text: Option<&str>,
) -> AcpToolCallState {
    let mut data = json!({ "name": "subagent", "rawInput": raw_input });
    if let Some(text) = text {
        data["content"] =
            json!([{ "type": "content", "content": { "type": "text", "text": text } }]);
    }
    AcpToolCallState {
        tool_call_id: "call-1".to_owned(),
        kind: None,
        title: None,
        status: Some(status),
        command: None,
        detail: None,
        data: data.as_object().unwrap().clone(),
    }
}

#[test]
fn reads_the_task_of_a_subagent_call_flat_or_wrapped() {
    let run = json!({ "action": "run", "task": "Look", "model": "m" });
    for input in [run.clone(), json!({ "request": run })] {
        let tool = subagent_tool(AcpToolCallStatus::InProgress, input, Some("partial"));
        assert_eq!(
            extract_fx_subagent_update(&tool),
            Some(AcpAdapterV2SubagentUpdate {
                native_task_id: "call-1".to_owned(),
                prompt: "Look".to_owned(),
                title: None,
                model: Some("m".to_owned()),
                status: AcpSubagentUpdateStatus::Running,
                child_session_id: None,
                result: None,
                suppress_normal_tool: true,
            })
        );
    }
    let message = json!({ "action": "message", "agent": "scout", "message": "Go on" });
    let tool = subagent_tool(AcpToolCallStatus::Completed, message, None);
    let update = extract_fx_subagent_update(&tool).unwrap();
    assert_eq!(
        (
            update.prompt.as_str(),
            update.title.as_deref(),
            update.result
        ),
        ("Go on", Some("scout"), None)
    );
    for input in [
        json!({ "action": "stop" }),
        json!({ "action": "run" }),
        json!({ "action": "run", "task": "Look", "model": null }),
    ] {
        let tool = subagent_tool(AcpToolCallStatus::Completed, input, None);
        assert_eq!(extract_fx_subagent_update(&tool), None);
    }
    let mut other = subagent_tool(AcpToolCallStatus::Completed, json!({}), None);
    other.data.insert("name".to_owned(), json!("shell"));
    assert_eq!(extract_fx_subagent_update(&other), None);
}

#[test]
fn reads_the_reply_or_the_failure_of_a_subagent_call() {
    use AcpSubagentUpdateStatus::{Completed, Failed};
    use AcpToolCallStatus as Tool;
    for (tool_status, text, status, result) in [
        (
            Tool::Completed,
            r#"{"ok":true,"result":"Done"}"#,
            Completed,
            "Done",
        ),
        (
            Tool::Completed,
            r#"{"ok":false,"result":"No"}"#,
            Failed,
            "No",
        ),
        (Tool::Completed, "plain", Completed, "plain"),
        (
            Tool::Failed,
            r#"{"error":{"message":"m","code":"c","details":{"error":"Cancelled"}}}"#,
            Failed,
            "Cancelled",
        ),
        (
            Tool::Failed,
            r#"{"error":{"message":"m","code":"c"}}"#,
            Failed,
            "m",
        ),
        (Tool::Failed, r#"{"error":{"code":"c"}}"#, Failed, "c"),
        (
            Tool::Failed,
            r#"{"error":{"code":1}}"#,
            Failed,
            r#"{"error":{"code":1}}"#,
        ),
    ] {
        let input = json!({ "action": "run", "task": "Look" });
        let update =
            extract_fx_subagent_update(&subagent_tool(tool_status, input, Some(text))).unwrap();
        assert_eq!(
            (update.status, update.result.as_deref()),
            (status, Some(result))
        );
    }
}

#[test]
fn adds_what_fx_supports_to_the_acp_capabilities() {
    let (fx, acp) = (
        fx_provider_capabilities_v2(),
        acp_provider_capabilities_v2(),
    );
    let mut changed = Vec::new();
    for (group, values) in fx.as_object().unwrap() {
        for (name, value) in values.as_object().unwrap() {
            if acp[group].get(name) != Some(value) {
                changed.push(format!("{group}.{name}={value}"));
            }
        }
    }
    changed.sort();
    assert_eq!(
        changed,
        [
            "checkpointing.providerCanReadConversationSnapshot=true",
            "sessions.supportsModelSwitchInSession=true",
            "subagents.emitsSubagentLifecycle=true",
            "subagents.supportsSubagents=true",
            "threads.canReadThreadSnapshot=true",
            "tools.supportsMcpTools=true",
        ]
    );
}

const SESSION_ID: &str = "fx-session-01";
/// The model `fx status --json` reports in the thread's folder, on the gateway.
const FX_DEFAULT_MODEL: &str = "anthropic/claude-opus-5.5";
const NAMED_MODEL: &str = "anthropic/claude-sonnet-5.5";
const CUSTOM_MODEL: &str = "openai/gpt-6.1-sol";
const CODEX_MODEL: &str = "gpt-6.1-sol";
const GATEWAY_MODELS: &[&str] = &[NAMED_MODEL, FX_DEFAULT_MODEL, "openai/gpt-5.6-sol"];
const FX_0_0_13_MODES: &[&str] = &["code", "ask"];
/// fx 0.0.14+, after vercel-labs/fx#1189.
const FX_MAIN_MODES: &[&str] = &["auto", "ask", "full-access"];

fn select(id: &str, category: &str, current: &str, values: &[&str]) -> Value {
    let options: Vec<Value> = values
        .iter()
        .map(|value| json!({ "value": value, "name": value }))
        .collect();
    json!({
        "id": id, "name": id, "category": category, "type": "select",
        "currentValue": current, "options": options,
    })
}

/// `fxConfig`.
#[derive(Clone, Copy)]
struct Config {
    model: &'static str,
    modes: &'static [&'static str],
    mode: &'static str,
    backend: &'static str,
    models: &'static [&'static str],
}

fn config(model: &'static str, modes: &'static [&'static str]) -> Config {
    Config {
        model,
        modes,
        mode: "ask",
        backend: "gateway",
        models: GATEWAY_MODELS,
    }
}

fn on_codex(models: &'static [&'static str]) -> Config {
    Config {
        backend: "codex",
        models,
        ..config(CODEX_MODEL, FX_0_0_13_MODES)
    }
}

impl Config {
    fn options(self) -> Vec<Value> {
        let efforts = ["auto", "low", "medium", "high", "xhigh", "max"];
        vec![
            select(
                "provider",
                "model",
                self.backend,
                &["gateway", "codex", "grok"],
            ),
            select("model", "model", self.model, self.models),
            select("mode", "mode", self.mode, self.modes),
            select("effort", "thought_level", "xhigh", &efforts),
        ]
    }

    /// `fxSession`: fx 0.0.13 reports `ask` while it enforces its saved default until a client
    /// writes the mode.
    fn session(self) -> Value {
        let modes: Vec<Value> = self
            .modes
            .iter()
            .map(|id| json!({ "id": id, "name": id }))
            .collect();
        json!({
            "sessionId": SESSION_ID,
            "configOptions": self.options(),
            "modes": { "currentModeId": "ask", "availableModes": modes },
        })
    }
}

fn initialize() -> Vec<Value> {
    vec![
        outbound("initialize", json!("<any>")),
        answer(
            "initialize",
            json!({
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": true,
                    "promptCapabilities": { "image": true, "audio": false, "embeddedContext": true },
                },
                "agentInfo": { "name": "fx", "title": "fx", "version": "0.0.13" },
                "authMethods": [],
            }),
        ),
    ]
}

/// `setConfig`.
fn set_config(config_id: &str, value: &str, after: Config) -> [Value; 2] {
    [
        outbound(
            "session/set_config_option",
            json!({ "sessionId": SESSION_ID, "configId": config_id, "value": value }),
        ),
        answer(
            "session/set_config_option",
            json!({ "configOptions": after.options() }),
        ),
    ]
}

fn new_session() -> Value {
    outbound(
        "session/new",
        json!({
            "cwd": "<workspace>",
            "mcpServers": "<any>",
            "_meta": { "fx": { "profileMcpServers": true } },
        }),
    )
}

fn prompted() -> [Value; 2] {
    [
        outbound("session/prompt", json!("<any>")),
        answer("session/prompt", json!({ "stopReason": "end_turn" })),
    ]
}

struct FxSession {
    frames: Vec<Value>,
    runtime_mode: &'static str,
    model: &'static str,
    default_backend: &'static str,
    mode_options: &'static [(&'static str, &'static str)],
    load: bool,
    turn_model: Option<&'static str>,
}

impl FxSession {
    fn new(runtime_mode: &'static str, frames: Vec<Vec<Value>>) -> Self {
        Self {
            frames: frames.concat(),
            runtime_mode,
            model: "default",
            default_backend: "gateway",
            mode_options: &[],
            load: false,
            turn_model: None,
        }
    }

    /// `openFxSession`.
    async fn open(self) -> Result<(), ProviderAdapterV2Error> {
        let script = WireScript::new(self.frames);
        let services = WireServices::make();
        let (agent, default_backend) = (script.clone(), self.default_backend);
        let adapter = make_fx_adapter_v2(
            FxAdapterV2Options {
                instance_id: "instance".to_owned(),
                settings: FxSettings {
                    enabled: true,
                    ..FxSettings::default()
                },
                environment: HashMap::new(),
                self_invocation: SelfInvocation {
                    command: "t3".to_owned(),
                    entrypoint: None,
                },
                // "Default" resolves in the thread's own folder.
                default_choice: Some(Arc::new(move |cwd| {
                    let choice = (cwd == WORKSPACE).then(|| FxModelChoice {
                        backend: Some(default_backend.to_owned()),
                        model: FX_DEFAULT_MODEL.to_owned(),
                    });
                    std::future::ready(choice).boxed()
                })),
                native_logging: None,
                test_hooks: None,
                make_runtime: Some(Arc::new(move |input| {
                    let runtime: AcpRuntimeRef = agent.runtime(input);
                    std::future::ready(Ok(runtime)).boxed()
                })),
                assert_complete: None,
            },
            services.services.clone(),
            Arc::new(|_| panic!("the scripted agent replaces the launch")),
        )
        .await;
        // The thread's effort matches the session's, so no effort write is scripted.
        let options = [&[("effort", "xhigh")], self.mode_options].concat();
        let opened = WireSession::open(
            &adapter,
            self.runtime_mode,
            selection(self.model, &options),
            self.load.then_some(SESSION_ID),
        )
        .await;
        let mut session = match opened {
            Ok(session) => session,
            Err(error) => {
                script.assert_complete().await;
                return Err(error);
            }
        };
        if let Some(model) = self.turn_model {
            session.start(1, selection(model, &options)).await;
            session.collect_turn().await;
        }
        session.close(&script).await;
        Ok(())
    }
}

// FxAdapterV2.test.ts:280, 3 rows
#[tokio::test]
async fn runs_auto_as_code_on_0_0_13_and_auto_and_full_access_as_fx_names_them_later() {
    for (runtime_mode, modes, written) in [
        ("auto", FX_0_0_13_MODES, "code"),
        ("auto", FX_MAIN_MODES, "auto"),
        ("full-access", FX_MAIN_MODES, "full-access"),
    ] {
        let state = config(FX_DEFAULT_MODEL, modes);
        let after = Config {
            mode: written,
            ..state
        };
        FxSession::new(
            runtime_mode,
            vec![
                initialize(),
                vec![new_session(), answer("session/new", state.session())],
                set_config("mode", written, after).to_vec(),
            ],
        )
        .open()
        .await
        .unwrap();
    }
}

// FxAdapterV2.test.ts:315
#[tokio::test]
async fn keeps_supervised_sessions_in_the_mode_set_by_their_runtime_policy() {
    let state = config(FX_DEFAULT_MODEL, FX_MAIN_MODES);
    FxSession {
        mode_options: &[("_t3/session-mode", "auto"), ("mode", "auto")],
        ..FxSession::new(
            "approval-required",
            vec![
                initialize(),
                vec![new_session(), answer("session/new", state.session())],
                set_config("mode", "ask", state).to_vec(),
            ],
        )
    }
    .open()
    .await
    .unwrap();
}

// FxAdapterV2.test.ts:336, 3 rows
#[tokio::test]
async fn restores_default_only_when_its_backend_is_selectable() {
    for (backend, has_backend_option, restore) in [
        ("gateway", true, true),
        ("unavailable", true, false),
        ("gateway", false, false),
    ] {
        let named = config(NAMED_MODEL, FX_0_0_13_MODES);
        let restored = config(FX_DEFAULT_MODEL, FX_0_0_13_MODES);
        let mut loaded = named.session();
        if !has_backend_option {
            loaded["configOptions"].as_array_mut().unwrap().remove(0);
        }
        let mut frames = vec![
            initialize(),
            vec![
                outbound(
                    "session/load",
                    json!({
                        "sessionId": SESSION_ID,
                        "cwd": "<workspace>",
                        "mcpServers": "<any>",
                        "_meta": { "fx": { "profileMcpServers": true } },
                    }),
                ),
                answer("session/load", loaded),
            ],
        ];
        if restore {
            frames.push(set_config("model", FX_DEFAULT_MODEL, restored).to_vec());
        }
        let after = if restore { restored } else { named };
        frames.push(set_config("mode", "ask", after).to_vec());
        FxSession {
            default_backend: backend,
            load: true,
            ..FxSession::new("approval-required", frames)
        }
        .open()
        .await
        .unwrap();
    }
}

// FxAdapterV2.test.ts:383. `fx status` names a gateway model, but this loaded session runs on
// Codex, whose catalog lacks it: the backend goes back first.
#[tokio::test]
async fn moves_a_loaded_session_on_another_backend_back_to_fxs_default_backend() {
    let codex = on_codex(&[CODEX_MODEL]);
    for model_available in [true, false] {
        // fx then runs the gateway model it saved for that backend.
        let gateway = Config {
            models: if model_available {
                GATEWAY_MODELS
            } else {
                &[NAMED_MODEL]
            },
            ..config(NAMED_MODEL, FX_0_0_13_MODES)
        };
        let mut frames = vec![
            initialize(),
            vec![
                outbound("session/load", json!("<any>")),
                answer("session/load", codex.session()),
            ],
            set_config("provider", "gateway", gateway).to_vec(),
        ];
        if model_available {
            let restored = config(FX_DEFAULT_MODEL, FX_0_0_13_MODES);
            frames.push(set_config("model", FX_DEFAULT_MODEL, restored).to_vec());
            frames.push(set_config("mode", "ask", restored).to_vec());
        } else {
            frames.push(set_config("provider", "codex", codex).to_vec());
        }
        let opened = FxSession {
            load: true,
            ..FxSession::new("approval-required", frames)
        }
        .open()
        .await;
        // The refusal's message is asserted in `server_acp_support`: `OpenSession` has no cause.
        assert_eq!(
            opened.err().map(|error| error.tag()),
            (!model_available).then_some("ProviderAdapterOpenSessionError")
        );
    }
}

// FxAdapterV2.test.ts:453
#[tokio::test]
async fn switches_the_sessions_backend_then_its_model_for_a_backends_model() {
    let codex = on_codex(&[CODEX_MODEL, "gpt-5.4-mini"]);
    FxSession {
        model: "codex:gpt-6.1-sol",
        turn_model: Some("gateway:openai/gpt-5.6-sol"),
        ..FxSession::new(
            "approval-required",
            vec![
                initialize(),
                vec![
                    outbound("session/new", json!("<any>")),
                    answer(
                        "session/new",
                        config(FX_DEFAULT_MODEL, FX_0_0_13_MODES).session(),
                    ),
                ],
                // fx already picks the thread's model on Codex, so only the backend is written.
                set_config("provider", "codex", codex).to_vec(),
                set_config("mode", "ask", codex).to_vec(),
                // The next turn moves the same session to a gateway model; the id after the
                // backend goes to fx whole, slash included.
                set_config("provider", "gateway", config(NAMED_MODEL, FX_0_0_13_MODES)).to_vec(),
                set_config(
                    "model",
                    "openai/gpt-5.6-sol",
                    config("openai/gpt-5.6-sol", FX_0_0_13_MODES),
                )
                .to_vec(),
                prompted().to_vec(),
            ],
        )
    }
    .open()
    .await
    .unwrap();
}

// FxAdapterV2.test.ts:505. fx 0.0.13's gateway takes any model id, so a custom model reaches fx
// instead of running on another, and switching back afterwards leaves it again.
#[tokio::test]
async fn sends_a_custom_model_fx_does_not_list_and_leaves_it_for_default() {
    let custom = config(CUSTOM_MODEL, FX_0_0_13_MODES);
    let default = config(FX_DEFAULT_MODEL, FX_0_0_13_MODES);
    FxSession {
        model: CUSTOM_MODEL,
        turn_model: Some("default"),
        ..FxSession::new(
            "approval-required",
            vec![
                initialize(),
                vec![
                    outbound("session/new", json!("<any>")),
                    answer("session/new", default.session()),
                ],
                set_config("model", CUSTOM_MODEL, custom).to_vec(),
                set_config("mode", "ask", custom).to_vec(),
                // fx runs the custom model now, so the write must go out again.
                set_config("model", FX_DEFAULT_MODEL, default).to_vec(),
                prompted().to_vec(),
            ],
        )
    }
    .open()
    .await
    .unwrap();
}

#[tokio::test]
async fn runs_a_whole_turn_through_the_adapter_of_a_driver_instance() {
    let mut on_medium = config(FX_DEFAULT_MODEL, FX_0_0_13_MODES).options();
    on_medium[3]["currentValue"] = json!("medium");
    let written = |config_id: &str, value: &str| {
        let mut frames = set_config(config_id, value, config(FX_DEFAULT_MODEL, FX_0_0_13_MODES));
        frames[1] = answer(
            "session/set_config_option",
            json!({ "configOptions": on_medium }),
        );
        frames.to_vec()
    };
    let failed = json!({ "code": -32603, "message": "Internal error" });
    let script = WireScript::new(
        [
            initialize(),
            vec![
                new_session(),
                answer(
                    "session/new",
                    config(FX_DEFAULT_MODEL, FX_0_0_13_MODES).session(),
                ),
            ],
            // A thread without an effort runs on T3's default one.
            written("effort", "medium"),
            // fx enforces its saved mode until a client writes one.
            written("mode", "ask"),
            whole_turn_frames(SESSION_ID, &failed),
        ]
        .concat(),
    );
    let (spawn, commands) = recording_spawner(|_| {
        let status = json!({ "kind": "status", "auth": "missing", "model": FX_DEFAULT_MODEL });
        (status.to_string(), 0)
    });
    let launches = Arc::new(Mutex::new(Vec::new()));
    let mut adapter = acp_services("/home");
    adapter.session_runtime = {
        let (launches, layer) = (Arc::clone(&launches), script.layer());
        Arc::new(move |options| {
            lock(&launches).push(options.spawn.clone());
            layer(options)
        })
    };
    let env = FxDriverEnv {
        adapter,
        snapshot: snapshot_services(spawn),
    };
    let input = ProviderDriverCreateInput {
        enabled: false,
        environment: vec![json!({ "name": "FX_MARK", "value": "own", "sensitive": false })],
        ..create_input(
            "instance",
            FxSettings {
                binary_path: "/opt/fx".to_owned(),
                ..FxSettings::default()
            },
        )
    };
    let (instance, _snapshot) = create_fx_provider_instance(input, env).await.unwrap();
    let adapter = &*instance.orchestration_adapter;
    let failure = run_whole_turn(adapter, &script, "default").await;
    assert_eq!(failure["message"], "Provider turn failed.");
    // "Default" is read in the thread's own folder.
    let commands = recorded(&commands);
    assert!(!commands.is_empty());
    for command in &commands {
        assert_eq!(command.args, ["status", "--json"]);
        assert_eq!(command.cwd.as_deref(), Some(WORKSPACE));
    }
    let launches = lock(&launches);
    assert_eq!(launches.len(), 1);
    assert_eq!(launches[0].command, "/opt/fx");
    assert_eq!(launches[0].args, ["acp"]);
    assert_eq!(launches[0].env.as_ref().unwrap()["FX_MARK"], "own");
}
