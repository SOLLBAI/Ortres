#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! Port of `clineThinking.test.ts` and of the cases of `AcpRegistryAdapterV2.test.ts` that depend
//! on the registry flavor. The TypeScript cases run a mock agent process; here a fake
//! `AcpSessionRuntime.layer` records what it is built with, or a scripted agent answers.

use std::sync::atomic::{AtomicU64, Ordering};

use pretty_assertions::assert_eq;
use tokio::sync::Notify;

use super::*;
use crate::provider_acp::server_adapter::acp_model_selection_error::AcpUrlElicitation;
use crate::provider_acp::server_adapter::acp_wire_test_support::{
    WireScript, WireServices, WireSession, answer, outbound, selection, soon, wire_input,
};
use crate::provider_acp_registry::server_acp_registry_runtime_coordinator;
use crate::provider_acp_registry::server_acp_registry_support::AcpRegistryError;
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::ResolvedAcpRegistryAgent;
use crate::provider_adapter_input::{
    ProviderAdapterV2RuntimeRequestResponseInput, ProviderApprovalDecision,
};
use crate::provider_core::server_provider_adapter::ProviderAdapterV2;
use crate::server_acp_session_runtime::runtime::tests::{host, result, scripted_agent};
use crate::server_acp_session_runtime::runtime::{
    acp_session_runtime_layer, acp_shared_process_pools,
};

const SESSION: &str = "registry-session";

/// Resolves every agent to the same launch and records what it was asked for.
#[derive(Default)]
struct FakeCatalog {
    fails: bool,
    resolved: Mutex<Vec<(AcpRegistrySettings, HashMap<String, String>)>>,
}

impl AcpRegistryCatalog for FakeCatalog {
    fn resolve<'a>(
        &'a self,
        settings: &'a AcpRegistrySettings,
        cwd: &'a str,
        environment: &'a HashMap<String, String>,
    ) -> BoxFuture<'a, Result<ResolvedAcpRegistryAgent, AcpRegistryError>> {
        let asked = (settings.clone(), environment.clone());
        self.resolved.lock().unwrap().push(asked);
        let answer = if self.fails {
            Err(AcpRegistryError {
                reason: "runner_unavailable".to_owned(),
                detail: "Recorded the launch environment.".to_owned(),
            })
        } else {
            Ok(ResolvedAcpRegistryAgent {
                agent: None,
                distribution: "local".to_owned(),
                spawn: AcpSpawnInput {
                    command: "/ortres-test/no-such-agent".to_owned(),
                    args: vec!["acp".to_owned()],
                    cwd: cwd.to_owned(),
                    env: Some(HashMap::from([("FROM".to_owned(), "catalog".to_owned())])),
                    extend_env: None,
                    shell: None,
                },
            })
        };
        std::future::ready(answer).boxed()
    }
}

#[derive(Default)]
struct FakeLimits {
    learned: Mutex<Vec<(String, u64)>>,
}

impl KiloContextLimits for FakeLimits {
    fn learn(&self, model: &str, context: u64) -> bool {
        let mut learned = self.learned.lock().unwrap();
        learned.push((model.to_owned(), context));
        true
    }

    fn environment_for(&self, spawn: AcpSpawnInput) -> BoxFuture<'static, HashMap<String, String>> {
        assert_eq!(spawn.env.unwrap()["FROM"], "process");
        let environment = [("KILO_CONFIG_CONTENT".to_owned(), "{}".to_owned())];
        std::future::ready(HashMap::from(environment)).boxed()
    }
}

struct Fixture {
    catalog: Arc<FakeCatalog>,
    limits: Arc<FakeLimits>,
    launched: Arc<Mutex<Vec<AcpSessionRuntimeOptions>>>,
    services: AcpRegistryAdapterServices,
}

fn fixture(fails: bool) -> Fixture {
    let catalog = Arc::new(FakeCatalog {
        fails,
        ..FakeCatalog::default()
    });
    let limits = Arc::<FakeLimits>::default();
    let launched = Arc::<Mutex<Vec<AcpSessionRuntimeOptions>>>::default();
    let kilo_limits = Arc::clone(&limits);
    let launches = Arc::clone(&launched);
    let services = AcpRegistryAdapterServices {
        catalog: catalog.clone(),
        runtime_coordinator: None,
        session_runtime: Arc::new(move |options| {
            launches.lock().unwrap().push(options);
            std::future::ready(Err(AcpError::transport("spawn", "NotFound"))).boxed()
        }),
        kilo: KiloAcp {
            make_kilo_context_limits: Arc::new(move |cache_dir, instance_id| {
                assert_eq!((&*cache_dir, &*instance_id), ("/cache", "instance"));
                let limits: Arc<dyn KiloContextLimits> = kilo_limits.clone();
                std::future::ready(limits).boxed()
            }),
            context_window_from_error: Arc::new(|text| {
                text.contains("maximum context length").then_some(131_072)
            }),
            prompt_error_text: Arc::new(|error| {
                error["errorMessage"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            }),
            make_kilo_compaction_normalizer: Arc::new(|| {
                Arc::new(|update| vec![json!("kilo"), update])
            }),
        },
    };
    Fixture {
        catalog,
        limits,
        launched,
        services,
    }
}

fn options(config: Value) -> AcpRegistryAdapterV2Options {
    AcpRegistryAdapterV2Options {
        instance_id: "instance".to_owned(),
        settings: serde_json::from_value(config).unwrap(),
        display_name: None,
        environment: HashMap::new(),
        self_invocation: SelfInvocation {
            command: "/opt/ortres".to_owned(),
            entrypoint: None,
        },
        native_logging: None,
        make_runtime: None,
        continuation_requests: None,
        assert_complete: None,
        context_limits_cache_dir: Some("/cache".to_owned()),
    }
}

fn local(command_path: &str) -> Value {
    json!({ "source": "local", "commandPath": command_path })
}

fn agent(agent_id: &str) -> Value {
    json!({ "agentId": agent_id })
}

async fn flavor_of(config: Value) -> AcpSessionFlavor {
    make_acp_registry_flavor(&options(config), &fixture(false).services).await
}

fn thinking(level: Option<&str>) -> ModelSelection {
    let options: Vec<(&str, &str)> = level
        .iter()
        .map(|level| (CLINE_THINKING_OPTION_ID, *level))
        .collect();
    selection("cline-model", &options)
}

// clineThinking.test.ts:26 "gives each session of one instance its own level, in any order"
#[test]
fn gives_each_session_of_one_instance_its_own_level() {
    for level in ["high", "low", "high"] {
        let picked = cline_thinking_for_selection(Some(&thinking(Some(level))), "medium");
        assert_eq!(picked, level);
    }
}

// clineThinking.test.ts:33 "falls back to the instance default for an unset or unknown level"
#[test]
fn falls_back_to_the_instance_default_level() {
    for selection in [
        Some(thinking(Some("default"))),
        Some(thinking(Some("turbo"))),
        Some(thinking(None)),
        None,
    ] {
        let picked = cline_thinking_for_selection(selection.as_ref(), "medium");
        assert_eq!(picked, "medium");
    }
}

fn request_error(code: i64, message: &str) -> AcpError {
    AcpError {
        code,
        ..AcpError::invalid_params(message)
    }
}

// AcpRegistryAdapterV2.test.ts:645 "preserves and sanitizes structured ACP errors without exposing
// arbitrary defects"
#[test]
fn preserves_and_sanitizes_structured_acp_errors() {
    use OrchestrationV2ProviderFailureClass::{ProviderError, UsageLimit};
    let limit = "Rate limit exceeded for mistral (model: mistral-vibe-cli-latest).";
    assert_eq!(
        json!(acp_registry_prompt_failure(
            "mistral-vibe",
            &request_error(-31001, limit)
        )),
        json!({
            "class": "usage_limit",
            "message": limit,
            "code": "-31001",
            "retryable": null,
        })
    );
    let busy = request_error(-31001, "Agent busy.");
    for (agent_id, class) in [("other-agent", ProviderError), ("mistral-vibe", UsageLimit)] {
        assert_eq!(acp_registry_prompt_failure(agent_id, &busy).class, class);
    }
    for (message, class) in [
        (
            "429 Too Many Requests: you have exceeded your usage quota. Try again later.",
            UsageLimit,
        ),
        ("Rate limit reached for requests", UsageLimit),
        ("You have reached your usage limit.", UsageLimit),
        ("402 Payment Required: insufficient credits", ProviderError),
        ("Internal error", ProviderError),
        ("Request id 14291 failed", ProviderError),
    ] {
        let failure = acp_registry_prompt_failure("kilo", &request_error(-32603, message));
        assert_eq!(failure.class, class, "{message}");
    }
    let defect = std::io::Error::other("private defect");
    assert_eq!(
        acp_registry_prompt_failure("mistral-vibe", &defect).message,
        "Provider turn failed."
    );
    let secret = "Request rejected. api_key=private-key https://example.test/?token=secret";
    let rejected = acp_registry_prompt_failure("any-agent", &request_error(-32603, secret));
    assert!(rejected.message.contains("Request rejected."));
    assert!(!rejected.message.contains("private-key"));
    assert!(!rejected.message.contains("token=secret"));
}

// AcpRegistryAdapterV2.test.ts:1377 "launches Claude Agent on ACP v2 unless its instance
// environment decides", without its fallback session
#[tokio::test]
async fn launches_claude_agent_on_acp_v2_unless_its_environment_decides() {
    let name = "CLAUDE_AGENT_ACP_EXPERIMENTAL_V2";
    for (config, environment, expected) in [
        (agent("claude-acp"), None, Some("1")),
        (
            local("/opt/bin/claude-agent-acp"),
            Some(("PATH", "/opt/bin")),
            Some("1"),
        ),
        (agent("claude-acp"), Some((name, "0")), Some("0")),
        (agent("gemini"), None, None),
    ] {
        let fixture = fixture(true);
        let mut options = options(config);
        options.environment = environment
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        let wire = WireServices::make();
        let adapter =
            make_acp_registry_adapter_v2(options, &fixture.services, wire.services.clone()).await;
        let opened =
            WireSession::open(&adapter, "full-access", selection("default", &[]), None).await;
        assert!(opened.is_err());
        let resolved = fixture.catalog.resolved.lock().unwrap();
        assert_eq!(resolved[0].1.get(name).map(String::as_str), expected);
    }
}

// AcpRegistryAdapterV2.test.ts:1472 "never steers Copilot by cancelling its prompt"
#[tokio::test]
async fn never_steers_copilot_by_cancelling_its_prompt() {
    for (config, by_restart) in [
        (agent("github-copilot-cli"), false),
        (local(r"C:\tools\copilot.cmd"), false),
        (agent("gemini"), true),
    ] {
        let wire = WireServices::make();
        let services = fixture(false).services;
        let adapter =
            make_acp_registry_adapter_v2(options(config), &services, wire.services.clone()).await;
        let capabilities = json!(adapter.get_capabilities().await.unwrap());
        let turns = &capabilities["turns"];
        assert_eq!(turns["supportsInterrupt"], true);
        assert_eq!(turns["supportsActiveSteering"], false);
        assert_eq!(turns["supportsSteeringByInterruptRestart"], by_restart);
    }
}

// AcpRegistryAdapterV2.test.ts:1507 "gives HTTP-capable agents T3's MCP server over HTTP": the
// choice the flavor makes; which servers a session sends is the ACP adapter's part.
#[tokio::test]
async fn gives_http_capable_agents_the_mcp_server_over_http() {
    let mut command_code = local(r"C:\tools\cmdc.exe");
    command_code["commandArgs"] = json!(["acp"]);
    let mut node = local(r"C:\tools\node.exe");
    node["commandArgs"] = json!(["agent.mjs"]);
    for (config, http, deferred) in [
        (agent("github-copilot-cli"), true, Some(true)),
        (agent("gemini"), false, None),
        (command_code, true, None),
        (node, false, None),
        (agent("kilo"), true, None),
        (json!({ "source": "m3-native" }), true, None),
    ] {
        let flavor = flavor_of(config.clone()).await;
        assert_eq!(flavor.mcp_over_http, Some(http), "{config}");
        assert_eq!(flavor.defer_mcp_tools, deferred, "{config}");
    }
}

// AcpRegistryAdapterV2.test.ts:2234 "does not drop Hermes' reply after a background process
// finishes" and :455 "continues late output only for agy": the flags that decide it.
#[tokio::test]
async fn lets_only_agents_that_wake_themselves_continue_after_a_turn() {
    let hermes = json!({ "agentInfo": { "name": "hermes-agent", "version": "0.23.1" } });
    let other = json!({ "agentInfo": { "name": "generic-agent" } });
    for (config, initialized, continues) in [
        (local("node"), &hermes, true),
        (local("node"), &other, false),
        (local("/root/.local/bin/agy"), &other, true),
        (local(r"C:\tools\agy.exe"), &other, true),
        (local("/opt/bin/other-agent"), &other, false),
    ] {
        let is_agy = config["commandPath"].as_str().unwrap().contains("agy");
        let flavor = flavor_of(config).await;
        for flag in [
            flavor.enable_post_settle_continuation,
            flavor.defer_finalize_for_background_work,
        ] {
            let Some(AcpNegotiatedFlag::Negotiated(decide)) = flag else {
                panic!("the initialize reply decides");
            };
            assert_eq!(decide(initialized), continues);
        }
        assert_eq!(flavor.wake_on_detached_request, is_agy);
        assert_eq!(flavor.reply_ends_with_usage_update, is_agy);
    }
}

fn update(update: Value) -> Value {
    json!({
        "type": "emit_inbound",
        "label": "session/update",
        "frame": {
            "kind": "notification",
            "method": "session/update",
            "params": { "sessionId": SESSION, "update": update },
        },
    })
}

fn open_frames() -> Vec<Value> {
    vec![
        outbound("initialize", json!("<any>")),
        answer(
            "initialize",
            json!({ "protocolVersion": 1, "agentCapabilities": {}, "authMethods": [] }),
        ),
        outbound("session/new", json!("<any>")),
        answer("session/new", json!({ "sessionId": SESSION })),
        outbound("session/prompt", json!("<any>")),
    ]
}

/// The events of one turn of a scripted local agent.
async fn run_turn(command_path: &str, prompted: Vec<Value>) -> Vec<Value> {
    let script = WireScript::new(open_frames().into_iter().chain(prompted).collect());
    let agent = script.clone();
    let wire = WireServices::make();
    let options = AcpRegistryAdapterV2Options {
        make_runtime: Some(Arc::new(move |input| {
            let runtime = agent.runtime(input) as AcpRuntimeRef;
            std::future::ready(Ok(runtime)).boxed()
        })),
        ..options(local(command_path))
    };
    let services = fixture(false).services;
    let adapter = make_acp_registry_adapter_v2(options, &services, wire.services.clone()).await;
    let model = selection("default", &[]);
    let mut session = WireSession::open(&adapter, "full-access", model.clone(), None)
        .await
        .unwrap();
    session.start(1, model).await;
    let events = session.collect_turn().await;
    session.close(&script).await;
    events
}

// AcpRegistryAdapterV2.test.ts:2956 "counts per-turn usage for a local glm command"
#[tokio::test]
async fn counts_per_turn_usage_for_a_local_glm_command() {
    let usage = json!({ "totalTokens": 3_000, "inputTokens": 2_500, "outputTokens": 500 });
    let done = json!({ "stopReason": "end_turn", "usage": usage });
    let events = run_turn("/opt/glm/bin/glm", vec![answer("session/prompt", done)]).await;
    let completed = events
        .iter()
        .rfind(|event| {
            event["type"] == "provider_turn.updated"
                && event["providerTurn"]["status"] == "completed"
        })
        .unwrap();
    assert_eq!(
        completed["providerTurn"]["turnTokenUsage"],
        json!({
            "usageScope": "main_agent",
            "usageStatus": "complete",
            "hasSubagents": false,
            "inputTokens": 2_500,
            "outputTokens": 500,
        })
    );
    assert_eq!(events.last().unwrap()["status"], "completed");
}

struct Form {
    scenario: &'static str,
    config: Value,
    schema: Value,
    questions: Value,
    answers: Option<Value>,
    /// The `content` of the accepted answer; without one the form is cancelled.
    content: Option<Value>,
}

/// Droid 0.243.0 pairs each choice with an optional free-form companion field.
fn droid_schema() -> Value {
    let choice = |title: &str| {
        json!({
            "type": "string",
            "title": title,
            "description": "Which reply format?",
            "oneOf": [
                { "const": "option_0", "title": "JSON" },
                { "const": "option_1", "title": "Plain text" },
                { "const": "other", "title": "Other answer" },
            ],
        })
    };
    json!({
        "type": "object",
        "properties": {
            "question_1": choice("Format"),
            "question_1_other": { "type": "string" },
            "question_2": choice("Alternative"),
            "question_2_other": { "type": "string" },
        },
        "required": ["question_1", "question_2"],
    })
}

fn droid_questions() -> Value {
    let question = |id: &str, header: &str| {
        json!({
            "id": id,
            "header": header,
            "question": "Which reply format?",
            "options": [
                { "label": "JSON", "description": "JSON", "value": "option_0" },
                { "label": "Plain text", "description": "Plain text", "value": "option_1" },
            ],
        })
    };
    json!([
        question("question_1", "Format"),
        question("question_2", "Alternative")
    ])
}

fn omp() -> Value {
    let mut config = local("/usr/local/bin/omp");
    config["commandArgs"] = json!(["acp"]);
    config
}

fn omp_form(scenario: &'static str, answers: Value, content: Value) -> Form {
    Form {
        scenario,
        config: omp(),
        schema: json!({
            "type": "object",
            "properties": {
                "q0": {
                    "type": "string",
                    "title": "Approve this exact code-only commit?",
                    "description": "Safety-hook false positive",
                    "oneOf": [
                        {
                            "const": "Approve",
                            "title": "Approve",
                            "description": "Commit the verified fix.",
                        },
                        { "const": "Hold", "title": "Hold" },
                    ],
                    "default": "Approve",
                },
                "q0__other": { "type": "string", "title": "Other (type your own)" },
            },
        }),
        questions: json!([{
            "id": "q0",
            "header": "Safety-hook false positive",
            "question": "Approve this exact code-only commit?",
            "options": [
                {
                    "label": "Approve",
                    "value": "Approve",
                    "description": "Commit the verified fix.",
                },
                { "label": "Hold", "value": "Hold", "description": "Hold" },
            ],
            "required": false,
        }]),
        answers: Some(answers),
        content: Some(content),
    }
}

fn unrelated_form(scenario: &'static str, config: Value) -> Form {
    Form {
        scenario,
        config,
        schema: json!({ "type": "object", "properties": { "name": { "type": "string" } } }),
        questions: json!([{
            "id": "name",
            "header": "Question 1",
            "question": "Your answer?",
            "options": [],
            "required": false,
        }]),
        answers: Some(json!({ "name": "Ada" })),
        content: Some(json!({ "name": "Ada" })),
    }
}

fn droid_form(
    scenario: &'static str,
    config: Value,
    answers: Option<Value>,
    content: Option<Value>,
) -> Form {
    Form {
        scenario,
        config,
        schema: droid_schema(),
        questions: droid_questions(),
        answers,
        content,
    }
}

fn forms() -> Vec<Form> {
    let custom = json!({ "question_1": "option_1", "question_2": "Markdown" });
    let custom_content = json!({
        "question_1": "option_1",
        "question_2": "other",
        "question_2_other": "Markdown",
    });
    // What `appendUserInputAttachmentPaths` makes of an answer with two attachments.
    let attached = "\n\nAttached image \"shot.png\": \"/files/droid-shot.png\"\nAttached file \"spec.txt\": \"/files/droid-spec.txt\"";
    let notes = "option_1\n\nAttached notes: keep this custom text";
    vec![
        omp_form(
            "OMP selected option",
            json!({ "q0": "Approve" }),
            json!({ "q0": "Approve" }),
        ),
        omp_form(
            "OMP custom answer",
            json!({ "q0": "Please wait" }),
            json!({ "q0__other": "Please wait" }),
        ),
        // regression: #43335 a choice the schema leaves optional could not be skipped
        omp_form("OMP skipped optional choice", json!({}), json!({})),
        unrelated_form("OMP unrelated form uses generic mapping", omp()),
        droid_form(
            "preserves selected IDs and encodes custom answers",
            agent("factory-droid"),
            Some(custom.clone()),
            Some(custom_content.clone()),
        ),
        droid_form(
            "extracts the paired form for a local droid command",
            local("/opt/droid/bin/droid"),
            Some(custom),
            Some(custom_content),
        ),
        droid_form(
            "preserves selected labels and attachment paths in custom answers",
            agent("factory-droid"),
            Some(json!({ "question_1": format!("option_1{attached}"), "question_2": notes })),
            Some(json!({
                "question_1": "other",
                "question_1_other": format!("Plain text{attached}"),
                "question_2": "other",
                "question_2_other": notes,
            })),
        ),
        droid_form(
            "cancels without accepting answers",
            agent("factory-droid"),
            None,
            None,
        ),
        unrelated_form("falls back for an unrelated form", agent("factory-droid")),
        // OpenCode 2.1 pairs each qN choice with a qN_custom free-form companion.
        Form {
            scenario: "OpenCode keeps the selected option and hides the custom companion",
            config: {
                let mut config = local("/usr/local/bin/opencode");
                config["commandArgs"] = json!(["acp"]);
                config
            },
            schema: json!({
                "type": "object",
                "properties": {
                    "q0": {
                        "type": "string",
                        "title": "Color preference",
                        "description": "Which color do you prefer?",
                        "oneOf": [
                            {
                                "const": "red",
                                "title": "Red",
                                "description": "Choose the color red",
                            },
                            { "const": "blue", "title": "Blue" },
                        ],
                        "default": "red",
                    },
                    "q0_custom": {
                        "type": "string",
                        "title": "Color preference (other)",
                        "description": "Type your own answer",
                        "minLength": 1,
                    },
                },
            }),
            questions: json!([{
                "id": "q0",
                "header": "Color preference",
                "question": "Which color do you prefer?",
                "options": [
                    { "label": "Red", "description": "Choose the color red", "value": "red" },
                    { "label": "Blue", "description": "Blue", "value": "blue" },
                ],
                "allowCustomAnswer": true,
                "required": false,
            }]),
            answers: Some(json!({ "q0": "blue" })),
            content: Some(json!({ "q0": "blue" })),
        },
        Form {
            scenario: "OpenCode skipped optional choice",
            config: {
                let mut config = local("/usr/local/bin/opencode");
                config["commandArgs"] = json!(["acp"]);
                config
            },
            schema: json!({
                "type": "object",
                "properties": {
                    "q0": {
                        "type": "string",
                        "title": "Color preference",
                        "description": "Which color do you prefer?",
                        "oneOf": [
                            { "const": "red", "title": "Red", "description": "Choose the color red" },
                            { "const": "blue", "title": "Blue" },
                        ],
                    },
                    "q0_custom": {
                        "type": "string",
                        "title": "Color preference (other)",
                        "description": "Type your own answer",
                        "minLength": 1,
                    },
                },
            }),
            questions: json!([{
                "id": "q0",
                "header": "Color preference",
                "question": "Which color do you prefer?",
                "options": [
                    { "label": "Red", "description": "Choose the color red", "value": "red" },
                    { "label": "Blue", "description": "Blue", "value": "blue" },
                ],
                "allowCustomAnswer": true,
                "required": false,
            }]),
            answers: Some(json!({})),
            content: Some(json!({})),
        },
        Form {
            scenario: "OpenCode required choice left unanswered is cancelled",
            config: {
                let mut config = local("/usr/local/bin/opencode");
                config["commandArgs"] = json!(["acp"]);
                config
            },
            schema: json!({
                "type": "object",
                "properties": {
                    "q0": {
                        "type": "string",
                        "title": "Color preference",
                        "description": "Which color do you prefer?",
                        "oneOf": [
                            { "const": "red", "title": "Red", "description": "Choose the color red" },
                            { "const": "blue", "title": "Blue" },
                        ],
                    },
                    "q0_custom": {
                        "type": "string",
                        "title": "Color preference (other)",
                        "description": "Type your own answer",
                        "minLength": 1,
                    },
                },
                "required": ["q0"],
            }),
            questions: json!([{
                "id": "q0",
                "header": "Color preference",
                "question": "Which color do you prefer?",
                "options": [
                    { "label": "Red", "description": "Choose the color red", "value": "red" },
                    { "label": "Blue", "description": "Blue", "value": "blue" },
                ],
                "allowCustomAnswer": true,
            }]),
            answers: Some(json!({})),
            content: None,
        },
        Form {
            scenario: "Devin allowOther choice accepts a typed answer",
            config: agent("devin"),
            schema: json!({
                "type": "object",
                "properties": {
                    "q0": {
                        "type": "string",
                        "title": "Fruit",
                        "description": "Which fruit?",
                        "oneOf": [
                            { "const": "Apple", "title": "Apple" },
                            { "const": "Banana", "title": "Banana" },
                        ],
                    },
                },
                "required": ["q0"],
            }),
            questions: json!([{
                "id": "q0",
                "header": "Fruit",
                "question": "Which fruit?",
                "options": [
                    { "label": "Apple", "description": "Apple", "value": "Apple" },
                    { "label": "Banana", "description": "Banana", "value": "Banana" },
                ],
            }]),
            answers: Some(json!({ "q0": "Mango" })),
            content: Some(json!({ "q0": "Mango" })),
        },
    ]
}

// AcpAdapterV2.test.ts:2145 "Registry elicitation $scenario"
#[tokio::test]
async fn asks_the_question_of_a_form_and_answers_in_the_fields_of_its_agent() {
    for form in forms() {
        let scenario = form.scenario;
        let mut params = json!({
            "mode": "form",
            "sessionId": SESSION,
            "message": "Your answer?",
            "requestedSchema": form.schema,
        });
        if form.config == agent("devin") {
            params["_meta"] = json!({ "cognition.ai/allowOther": true });
        }
        let accepted = match form.content {
            Some(content) => json!({ "action": "accept", "content": content }),
            None => json!({ "action": "cancel" }),
        };
        let mut frames = open_frames();
        frames.extend([
            json!({
                "type": "emit_inbound",
                "label": "elicitation/create",
                "frame": { "kind": "request", "method": "elicitation/create", "params": params },
            }),
            json!({
                "type": "expect_outbound",
                "label": "elicitation/create.result",
                "frame": {
                    "kind": "response",
                    "method": "elicitation/create",
                    "result": accepted,
                },
            }),
            answer("session/prompt", json!({ "stopReason": "end_turn" })),
        ]);
        let script = WireScript::new(frames);
        let agent = script.clone();
        let wire = WireServices::make();
        let options = AcpRegistryAdapterV2Options {
            make_runtime: Some(Arc::new(move |input| {
                let runtime = agent.runtime(input) as AcpRuntimeRef;
                std::future::ready(Ok(runtime)).boxed()
            })),
            ..options(form.config)
        };
        let services = fixture(false).services;
        let adapter = make_acp_registry_adapter_v2(options, &services, wire.services.clone()).await;
        let model = selection("default", &[]);
        let mut session = WireSession::open(&adapter, "approval-required", model.clone(), None)
            .await
            .unwrap();
        session.start(1, model).await;
        let asked = session
            .until(|event| event["turnItem"]["type"] == "user_input_request")
            .await
            .pop()
            .unwrap();
        assert_eq!(asked["turnItem"]["questions"], form.questions, "{scenario}");
        let response = ProviderAdapterV2RuntimeRequestResponseInput {
            request_id: asked["turnItem"]["requestId"].as_str().unwrap().to_owned(),
            decision: None,
            feedback: None,
            answers: form.answers,
        };
        soon(session.runtime.respond_to_runtime_request(response))
            .await
            .unwrap();
        let events = session.collect_turn().await;
        assert_eq!(events.last().unwrap()["status"], "completed", "{scenario}");
        session.close(&script).await;
    }
}

// AcpRegistryAdapterV2.test.ts:3016 "surfaces Mistral's retry notice for a local vibe command"
#[tokio::test]
async fn surfaces_mistrals_retry_notice_for_a_local_vibe_command() {
    let retrying = json!({
        "type": "emit_inbound",
        "label": MISTRAL_VIBE_RETRYING,
        "frame": {
            "kind": "notification",
            "method": MISTRAL_VIBE_RETRYING,
            "params": {
                "sessionId": SESSION,
                "category": "rate_limited",
                "detail": "Backing off for 30s",
            },
        },
    });
    let reply = json!({
        "sessionUpdate": "agent_message_chunk",
        "content": { "type": "text", "text": "Done." },
    });
    let done = answer("session/prompt", json!({ "stopReason": "end_turn" }));
    let events = run_turn(
        "/opt/vibe/bin/vibe-acp",
        vec![retrying, update(reply), done],
    )
    .await;
    let retry = events
        .iter()
        .find(|event| event["type"] == "turn_item.updated" && event["turnItem"]["type"] == "error")
        .expect("a provider retry item");
    let item = &retry["turnItem"];
    assert_eq!(item["title"], "Provider retry");
    assert_eq!(item["failure"]["class"], "usage_limit");
    assert_eq!(item["retry"]["attempt"], 1);
    assert_eq!(events.last().unwrap()["status"], "completed");
}

#[tokio::test]
async fn recognizes_agents_by_registry_id_or_local_command() {
    for (config, form, usage, claude, kimi, extensions) in [
        (agent("factory-droid"), true, false, false, false, false),
        (local("/bin/droid"), true, false, false, false, false),
        (local(r"C:\bin\OMP.CMD"), true, false, false, false, false),
        (agent("opencode-v2"), true, false, false, false, false),
        (local("opencode-v2.exe"), true, false, false, false, false),
        (agent("glm-acp-agent"), false, true, false, false, false),
        (agent("claude-acp"), false, false, true, false, false),
        (agent("kimi-code"), false, false, false, true, false),
        (local("kimi"), false, false, false, true, false),
        (agent("mistral-vibe"), false, false, false, false, true),
        (local("mistral-vibe-acp"), false, false, false, false, true),
        (
            agent("github-copilot-cli"),
            false,
            false,
            false,
            false,
            true,
        ),
        (local("kimi.bat"), false, false, false, false, false),
        // A registry agent is known by its id, whatever its unused local command says.
        (
            json!({ "agentId": "gemini", "commandPath": "droid" }),
            false,
            false,
            false,
            false,
            false,
        ),
    ] {
        let flavor = flavor_of(config.clone()).await;
        assert_eq!(flavor.extract_elicitation_form.is_some(), form, "{config}");
        assert_eq!(flavor.reports_per_turn_prompt_usage, usage, "{config}");
        assert_eq!(flavor.follow_agent_work_state, claude, "{config}");
        assert_eq!(flavor.watch_prompt_outcome.is_some(), kimi, "{config}");
        assert_eq!(flavor.register_extensions.is_some(), extensions, "{config}");
        assert!(flavor.compact_via_advertised_command, "{config}");
    }
    let native = flavor_of(json!({ "source": "m3-native" })).await;
    assert!(native.supports_multiple_sessions_per_process);
    assert_eq!(
        native.shared_process_needs_distinct_directories,
        Some(false)
    );
}

#[tokio::test]
async fn restarts_cline_only_when_its_level_changes() {
    let mut config = agent("cline");
    config["thinking"] = json!("medium");
    let flavor = flavor_of(config).await;
    assert!(flavor.user_request_before_instructions);
    assert_eq!(
        flavor.owned_model_option_ids,
        Some(vec!["cline_thinking".to_owned()])
    );
    let restarts = flavor.selection_requires_runtime_restart.unwrap();
    let (medium, high) = (thinking(Some("medium")), thinking(Some("high")));
    assert!(!restarts(&thinking(None), &medium));
    assert!(restarts(&medium, &high));
}

#[tokio::test]
async fn reads_devin_and_copilot_subagents() {
    let tool = |data: Value| AcpToolCallState {
        tool_call_id: "task-1".to_owned(),
        kind: None,
        title: None,
        status: None,
        command: None,
        detail: None,
        data: data.as_object().unwrap().clone(),
    };
    let devin = flavor_of(agent("devin")).await;
    let started = json!({ "agentId": "child-1", "task": "Look around", "title": "Look" });
    let update = devin.extract_subagent_update.unwrap()(&tool(json!({
        "meta": { "cognition.ai/subagent_started": started },
    })))
    .unwrap();
    assert_eq!(update.prompt, "Look around");
    assert_eq!(update.title.as_deref(), Some("Look"));
    assert_eq!(update.status, AcpSubagentUpdateStatus::Running);
    assert_eq!(
        devin.client_capabilities_meta.unwrap()["cognition.ai/subagentSupport"],
        true
    );

    let copilot = flavor_of(agent("github-copilot-cli")).await;
    let input = json!({ "agent_type": "explore", "prompt": "Look around" });
    let update =
        copilot.extract_subagent_update.unwrap()(&tool(json!({ "rawInput": input }))).unwrap();
    assert_eq!(update.native_task_id, "task-1");
    assert_eq!(
        update.child_session_id.as_deref(),
        Some("copilot-task:task-1")
    );
    assert!(copilot.always_set_model);
    let lost = AcpError {
        method: Some("session/prompt".to_owned()),
        ..request_error(
            -32603,
            "session event delivery failed: session not found: abc",
        )
    };
    let restart = copilot.restart_runtime_after_prompt_error.unwrap();
    assert!(restart(&lost));
    assert!(!restart(&request_error(-32603, "other")));
}

#[tokio::test]
async fn launches_the_resolved_agent_with_the_selection_and_process_environment() {
    let fixture = fixture(false);
    let mut config = agent("cline");
    config["authMethodId"] = json!("oauth");
    config["customModels"] = json!([{ "slug": "own-model", "name": "Own" }]);
    let flavor = make_acp_registry_flavor(&options(config), &fixture.services).await;
    let mut input = wire_input();
    input.model_selection = thinking(Some("high"));
    input.process_environment = Some(HashMap::from([
        ("FROM".to_owned(), "process".to_owned()),
        ("ORTRES_THREAD_ID".to_owned(), "thread-1".to_owned()),
    ]));
    assert!((flavor.make_runtime)(input).await.is_err());
    assert_eq!(
        fixture.catalog.resolved.lock().unwrap()[0].0.thinking,
        "high"
    );
    let launched = fixture.launched.lock().unwrap();
    assert_eq!(launched[0].auth_method_id.as_deref(), Some("oauth"));
    assert_eq!(
        launched[0].custom_models,
        Some(vec!["own-model".to_owned()])
    );
    assert_eq!(launched[0].spawn.env.as_ref().unwrap()["FROM"], "process");
    assert_eq!(
        launched[0].spawn.env.as_ref().unwrap()["ORTRES_THREAD_ID"],
        "thread-1"
    );
}

#[tokio::test]
async fn names_the_agent_it_could_not_resolve() {
    for (config, command) in [(agent("gemini"), "gemini"), (local("x"), "acpRegistry")] {
        let flavor = make_acp_registry_flavor(&options(config), &fixture(true).services).await;
        let Err(error) = (flavor.make_runtime)(wire_input()).await else {
            panic!("the catalog failed");
        };
        assert_eq!(error.tag(), "AcpSpawnError");
        assert_eq!(
            error.error_message,
            format!("Failed to spawn ACP process for command: {command}")
        );
        assert_eq!(
            error.cause.as_deref(),
            Some("Recorded the launch environment.")
        );
    }
}

#[tokio::test]
async fn gives_kilo_the_context_windows_it_learned() {
    let fixture = fixture(false);
    let flavor = make_acp_registry_flavor(&options(agent("kilo")), &fixture.services).await;
    assert!(flavor.supports_compaction);
    assert!(!flavor.compact_via_advertised_command);
    assert!(flavor.supports_multiple_sessions_per_process);
    assert_eq!(
        flavor.capabilities["tools"]["readsMcpServerInstructions"],
        true
    );
    let normalize = flavor.normalize_session_update.unwrap();
    assert_eq!(normalize(json!(1)), [json!("kilo"), json!(1)]);

    let mut input = wire_input();
    input.process_environment = Some(HashMap::from([("FROM".to_owned(), "process".to_owned())]));
    assert!((flavor.make_runtime)(input).await.is_err());
    let launched = fixture.launched.lock().unwrap();
    assert_eq!(
        launched[0].spawn.env.as_ref().unwrap()["KILO_CONFIG_CONTENT"],
        "{}"
    );

    let observe = flavor.observe_prompt_error.unwrap();
    let refusal = request_error(
        -32603,
        "This model's maximum context length is 131072 tokens",
    );
    observe(&refusal, None);
    observe(
        &request_error(-32603, "other"),
        Some(&selection("a/b", &[])),
    );
    observe(&refusal, Some(&selection("a/b", &[])));
    assert_eq!(
        *fixture.limits.learned.lock().unwrap(),
        [("a/b".to_owned(), 131_072)]
    );
}

/// The whole path with the real functions: a refusal ends up in the next process's config.
#[tokio::test]
async fn starts_the_next_kilo_with_the_window_a_refusal_named() {
    let mut fixture = fixture(false);
    fixture.services.kilo = KiloAcp::default();
    let cache = tempfile::tempdir().unwrap();
    let options = AcpRegistryAdapterV2Options {
        context_limits_cache_dir: Some(cache.path().to_str().unwrap().to_owned()),
        ..options(agent("kilo"))
    };
    let flavor = make_acp_registry_flavor(&options, &fixture.services).await;
    let normalize = flavor.normalize_session_update.unwrap();
    let other = json!({ "sessionId": SESSION, "update": { "sessionUpdate": "plan" } });
    assert_eq!(normalize(other.clone()), [other]);

    let observe = flavor.observe_prompt_error.unwrap();
    let refusal = request_error(
        -32603,
        "This model's maximum context length is 131072 tokens",
    );
    assert!((flavor.make_runtime)(wire_input()).await.is_err());
    observe(&refusal, Some(&selection("a/b", &[])));
    assert!((flavor.make_runtime)(wire_input()).await.is_err());

    let launched = fixture.launched.lock().unwrap();
    assert_eq!(
        launched[0]
            .spawn
            .env
            .as_ref()
            .unwrap()
            .get("KILO_CONFIG_CONTENT"),
        None
    );
    let config: Value =
        serde_json::from_str(&launched[1].spawn.env.as_ref().unwrap()["KILO_CONFIG_CONTENT"])
            .unwrap();
    let limit = json!({ "context": 131_072, "output": 32_000 });
    assert_eq!(
        config,
        json!({ "provider": { "a": { "models": { "b": { "limit": limit } } } } })
    );
}

#[tokio::test]
async fn publishes_what_a_session_advertises() {
    let coordinator = server_acp_registry_runtime_coordinator::layer();
    let mut fixture = fixture(false);
    fixture.services.runtime_coordinator = Some(coordinator.clone());
    let kilo = make_acp_registry_flavor(&options(agent("kilo")), &fixture.services).await;
    let command = json!({ "name": "review", "description": "Review" });
    kilo.on_available_commands_update.unwrap()(vec![command]).await;
    let commands = coordinator
        .get_available_commands("instance")
        .await
        .unwrap();
    let names: Vec<&Value> = commands["slashCommands"]
        .as_array()
        .unwrap()
        .iter()
        .map(|command| &command["name"])
        .collect();
    assert_eq!(names, ["review", "compact"]);
    assert!(kilo.unset_option_defaults.is_none());

    let copilot = agent("github-copilot-cli");
    let copilot = make_acp_registry_flavor(&options(copilot), &fixture.services).await;
    let defaults = copilot.unset_option_defaults.unwrap();
    assert_eq!(defaults().await, Vec::<Value>::new());
    let effort = json!({
        "id": "reasoning_effort",
        "name": "Reasoning",
        "category": "thought_level",
        "type": "select",
        "currentValue": "high",
        "options": [{ "value": "low", "name": "Low" }, { "value": "high", "name": "High" }],
    });
    copilot.on_session_configuration_update.unwrap()(vec![effort], None, None).await;
    assert_eq!(
        defaults().await,
        [json!({ "id": "reasoning_effort", "value": "high" })]
    );
}

#[tokio::test]
async fn offers_only_web_addresses_to_sign_in_with() {
    let coordinator = server_acp_registry_runtime_coordinator::layer();
    let mut fixture = fixture(false);
    fixture.services.runtime_coordinator = Some(coordinator.clone());
    let flavor = make_acp_registry_flavor(&options(agent("gemini")), &fixture.services).await;
    let on_url = flavor.on_url_elicitation.unwrap();
    for (elicitation_id, url) in [("id", "file:///etc/passwd"), (" ", "https://example.com/")] {
        let request = AcpUrlElicitation {
            elicitation_id: elicitation_id.to_owned(),
            url: url.to_owned(),
            message: String::new(),
        };
        assert!(!on_url(request).await);
    }
    assert_eq!(coordinator.get_url_auth_action("instance").await, None);
    let asked = on_url(AcpUrlElicitation {
        elicitation_id: " sign-in ".to_owned(),
        url: "https://example.com/sign-in".to_owned(),
        message: " Sign in ".to_owned(),
    });
    let asked = tokio::spawn(asked);
    let action = soon(async {
        loop {
            if let Some(action) = coordinator.get_url_auth_action("instance").await {
                return action;
            }
            tokio::task::yield_now().await;
        }
    })
    .await;
    asked.abort();
    assert_eq!(action["elicitationId"], "sign-in");
    assert_eq!(action["url"], "https://example.com/sign-in");
    assert_eq!(action["message"], "Sign in");
}

/// Until one start of an agent has succeeded, its starts run one at a time.
#[tokio::test]
async fn starts_alone_until_one_start_has_succeeded() {
    let mut fixture = fixture(false);
    fixture.services.runtime_coordinator = Some(server_acp_registry_runtime_coordinator::layer());
    let flavor = make_acp_registry_flavor(&options(agent("gemini")), &fixture.services).await;
    let start = flavor.with_runtime_startup.unwrap();
    let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    start(std::future::ready(false).boxed()).await;
    let held = start({
        let (reached, release) = (Arc::clone(&reached), Arc::clone(&release));
        async move {
            reached.notify_one();
            release.notified().await;
            true
        }
        .boxed()
    });
    let held = tokio::spawn(held);
    soon(reached.notified()).await;
    let ran = Arc::new(AtomicU64::new(0));
    let counted = Arc::clone(&ran);
    let second = tokio::spawn(start(
        async move {
            counted.fetch_add(1, Ordering::SeqCst);
            true
        }
        .boxed(),
    ));
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    release.notify_one();
    soon(held).await.unwrap();
    soon(second).await.unwrap();
    assert_eq!(ran.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn checks_a_kimi_prompt_against_its_session_log() {
    let home = tempfile::tempdir().unwrap();
    let mut options = options(agent("kimi-code"));
    let path = home.path().to_str().unwrap().to_owned();
    options
        .environment
        .insert("KIMI_CODE_HOME".to_owned(), path);
    let flavor = make_acp_registry_flavor(&options, &fixture(false).services).await;
    let watch = flavor.watch_prompt_outcome.unwrap();
    let check = watch("session-1".to_owned()).await;
    let log = home.path().join("sessions/workspace/session-1/agents/main");
    std::fs::create_dir_all(&log).unwrap();
    let ended = json!({
        "type": "turn.ended",
        "agentId": "main",
        "reason": "failed",
        "error": { "code": "provider.rate_limit", "message": "Slow down" },
    });
    std::fs::write(log.join("wire.jsonl"), format!("{ended}\n")).unwrap();
    let outcome = check(json!({ "stopReason": "end_turn" }), false)
        .await
        .unwrap();
    assert_eq!(
        outcome.failure.class,
        OrchestrationV2ProviderFailureClass::UsageLimit
    );
    assert_eq!(outcome.thread_disposition, ThreadDisposition::Reusable);
}

// New: the adapter on the real runtime and a small agent process.
#[tokio::test]
async fn runs_a_turn_with_an_agent_process() {
    let params = |update: Value| json!({ "sessionId": SESSION, "update": update });
    let send = |method: &str, params: Value| json!({ "jsonrpc": "2.0", "method": method, "params": params });
    let tool = json!({
        "toolCallId": "tool-call-1",
        "title": "Terminal",
        "kind": "execute",
        "status": "pending",
    });
    let mut tool_call = tool.clone();
    tool_call["sessionUpdate"] = json!("tool_call");
    let mut permission = send(
        "session/request_permission",
        json!({
            "sessionId": SESSION,
            "toolCall": tool,
            "options": [
                { "optionId": "allow-once", "name": "Allow once", "kind": "allow_once" },
                { "optionId": "reject-once", "name": "Reject", "kind": "reject_once" },
            ],
        }),
    );
    permission["id"] = json!(1);
    let agent = scripted_agent(&[
        vec![result(
            0,
            json!({ "protocolVersion": 1, "agentCapabilities": {}, "authMethods": [] }),
        )],
        vec![result(1, json!({ "sessionId": SESSION }))],
        vec![
            send(
                "session/update",
                params(json!({
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": "hello from the process" },
                })),
            ),
            send("session/update", params(tool_call)),
            permission,
        ],
        vec![result(2, json!({ "stopReason": "end_turn" }))],
    ]);

    let layer = acp_session_runtime_layer(host());
    let runtimes = Arc::<Mutex<Vec<AcpRuntimeRef>>>::default();
    let started = Arc::clone(&runtimes);
    let services = AcpRegistryAdapterServices {
        session_runtime: Arc::new(move |options| {
            let opening = layer(AcpSessionRuntimeOptions {
                spawn: agent.clone(),
                ..options
            });
            let started = Arc::clone(&started);
            async move {
                let runtime = opening.await?;
                started.lock().unwrap().push(Arc::clone(&runtime));
                Ok(runtime)
            }
            .boxed()
        }),
        ..fixture(false).services
    };
    let wire = WireServices::make();
    let adapter_services = AcpAdapterV2Services {
        make_shared_process_pool: acp_shared_process_pools(),
        ..wire.services.clone()
    };
    let options = options(local("/opt/ortres-test/agent"));
    let adapter = make_acp_registry_adapter_v2(options, &services, adapter_services).await;
    let model = selection("default", &[]);
    let mut session = WireSession::open(&adapter, "approval-required", model.clone(), None)
        .await
        .unwrap();
    session.start(1, model).await;
    let is_pending = |event: &Value| {
        event["type"] == "runtime_request.updated" && event["runtimeRequest"]["status"] == "pending"
    };
    let mut events = session.until(is_pending).await;
    let request = &events.last().unwrap()["runtimeRequest"]["id"];
    let response = ProviderAdapterV2RuntimeRequestResponseInput {
        request_id: request.as_str().unwrap().to_owned(),
        decision: Some(ProviderApprovalDecision::Accept),
        feedback: None,
        answers: None,
    };
    soon(session.runtime.respond_to_runtime_request(response))
        .await
        .unwrap();
    events.extend(session.collect_turn().await);
    assert_eq!(events.last().unwrap()["status"], "completed");
    assert!(json!(events).to_string().contains("hello from the process"));

    drop(session);
    drop(adapter);
    let runtime = runtimes.lock().unwrap().pop().unwrap();
    soon(async {
        while runtime.start().await.is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await;
    assert!(runtimes.lock().unwrap().is_empty(), "one agent process");
}

/// OrtresdInternal.ts refuses a configuration without `currentModelId`.
#[test]
fn a_live_configuration_without_a_model_names_none() {
    let configuration = AcpRegistryLiveConfiguration {
        models: Vec::new(),
        current_model_id: None,
        config_options: Vec::new(),
        model_option_ids: None,
        models_from_model_select: None,
    };
    assert_eq!(
        live_configuration_value(&configuration),
        json!({ "models": [], "currentModelId": null, "configOptions": [] })
    );
}
