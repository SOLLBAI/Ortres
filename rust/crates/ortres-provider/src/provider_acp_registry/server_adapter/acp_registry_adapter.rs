#![allow(dead_code, clippy::type_complexity)]

//! Port of `packages/provider-acp-registry/src/server/adapter.ts`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use ortres_shared::node_runtime::SelfInvocation;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::acp_tool_call::AcpToolCallState;
use crate::adapter_event::{
    OrchestrationV2ProviderFailure, OrchestrationV2ProviderFailureClass, ThreadDisposition,
};
use crate::custom_models::read_custom_model_entries;
use crate::provider_acp::server_adapter::acp_driver_services::AcpDriverServices;
use crate::provider_acp::server_adapter::acp_model_selection_error::{
    AcpCause, AcpEffect, AcpExtractedElicitationForm, AcpPromptOutcomeFailure, AcpTask,
};
use crate::provider_acp::server_adapter::acp_negotiated_flag::{
    AcpAdapterV2ClientTerminals, AcpAdapterV2SubagentUpdate, AcpNegotiatedFlag,
    AcpSubagentUpdateStatus, acp_provider_capabilities_v2,
};
use crate::provider_acp::server_adapter::acp_runtime::{
    AcpNotificationHandler, AcpRuntimeRef, AcpSharedProcessPoolRef,
};
use crate::provider_acp::server_adapter::acp_session::{AcpSessionFlavor, AcpSessionOptions};
use crate::provider_acp::server_adapter::acp_session_runtime_options::{
    AcpSessionRuntimeLayer, AcpSessionRuntimeOptions,
};
use crate::provider_acp::server_adapter::make_acp_adapter_v2::{
    AcpAdapterV2, AcpAdapterV2Services, make_acp_adapter_v2,
};
use crate::provider_acp::server_adapter::node_status::PromptOutcomeCheck;
use crate::provider_acp::server_adapter::prompt_inactivity_paused::acp_error_value;
use crate::provider_acp::server_adapter::{
    AcpAdapterV2ExtensionContext, AcpAdapterV2NativeLogging, AcpAdapterV2RuntimeInput, AcpCallback,
    AcpProviderRetryReport,
};
use crate::provider_acp_registry::server_acp_registry_runtime_coordinator::AcpRegistryRuntimeCoordinator;
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::{
    AcpSpawnInput, CLINE_THINKING_LEVELS, ClineAgentInput, is_cline_acp_registry_agent,
};
use crate::provider_acp_registry::server_claude_acp::{
    extract_claude_subagent_session_event, extract_claude_subagent_update,
    is_claude_provisional_subagent_tool,
};
use crate::provider_acp_registry::server_copilot_acp::{
    copilot_client_capabilities_meta, extract_copilot_subagent_update,
    is_copilot_lost_session_error, make_copilot_subagent_routing, register_copilot_extensions,
};
use crate::provider_acp_registry::server_devin_acp::{
    devin_answerable_permission_options, extract_devin_subagent_update,
    normalize_devin_session_update, normalize_devin_tool_call,
};
use crate::provider_acp_registry::server_droid_acp::extract_droid_elicitation_form;
use crate::provider_acp_registry::server_kilo_compaction::make_kilo_compaction_normalizer;
use crate::provider_acp_registry::server_kilo_context_limits::{
    context_window_from_error, make_kilo_context_limits, prompt_error_text,
};
use crate::provider_acp_registry::server_kimi_acp::make_kimi_prompt_outcome_watch;
use crate::provider_acp_registry::server_mcp_transport;
use crate::provider_acp_registry::server_omp_acp::extract_omp_elicitation_form;
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::{
    AcpRegistryCatalog, AcpRegistryUrlAuthAction, is_kilo_acp_agent, kilo_compact_command,
};
use crate::provider_acp_registry::server_probe::{
    AcpRegistryLiveConfiguration, bounded_text, normalize_acp_registry_commands,
    normalize_acp_registry_live_configuration, normalize_acp_registry_web_url,
};
use crate::provider_core::server_driver::ProviderDriverCreateInput;
use crate::provider_core::server_provider_continuation_requests::ProviderContinuationRequest;
use crate::provider_failure_text::{ProviderFailureInput, make_provider_failure};
use crate::provider_options::{ModelSelection, OptionValue};
use crate::server_acp_session_router::AcpError;
use crate::server_m3_native_acp::M3_NATIVE_SUPPORTS_MULTIPLE_SESSIONS;
use crate::server_opencode_acp::extract_open_code_elicitation_form;
use crate::settings::{AcpRegistrySettings, is_local_acp_source};

pub const ACP_REGISTRY_PROVIDER: &str = "acpRegistry";
/// `defaultInstanceIdForDriver(ACP_REGISTRY_PROVIDER)`.
pub const ACP_REGISTRY_DEFAULT_INSTANCE_ID: &str = ACP_REGISTRY_PROVIDER;
/// `CLINE_THINKING_OPTION_ID` of `packages/contracts/src/acpRegistry.ts`.
pub const CLINE_THINKING_OPTION_ID: &str = "cline_thinking";

pub type AcpRegistryRuntimeInput = AcpAdapterV2RuntimeInput<AcpSharedProcessPoolRef>;

type MakeRuntime = AcpTask<AcpRegistryRuntimeInput, Result<AcpRuntimeRef, AcpError>>;

/// `AcpRegistryAdapterV2Options`.
pub struct AcpRegistryAdapterV2Options {
    pub instance_id: String,
    pub settings: AcpRegistrySettings,
    pub display_name: Option<String>,
    pub environment: HashMap<String, String>,
    pub self_invocation: SelfInvocation,
    pub native_logging: Option<Arc<dyn Fn(&str) -> AcpAdapterV2NativeLogging + Send + Sync>>,
    pub make_runtime: Option<MakeRuntime>,
    /// `continuationRequests.offer`.
    pub continuation_requests: Option<AcpCallback<ProviderContinuationRequest>>,
    pub assert_complete: Option<AcpEffect<Result<(), AcpError>>>,
    /// Where Kilo's learned context windows are kept; without it Kilo gets none from Ortres.
    pub context_limits_cache_dir: Option<String>,
}

/// `KiloContextLimits` of `kiloContextLimits.ts`.
pub trait KiloContextLimits: Send + Sync {
    fn learn(&self, model: &str, context: u64) -> bool;
    fn environment_for(&self, spawn: AcpSpawnInput) -> BoxFuture<'static, HashMap<String, String>>;
}

pub type KiloCompactionNormalizer = Arc<dyn Fn(Value) -> Vec<Value> + Send + Sync>;

/// The functions of `kiloContextLimits.ts` and `kiloCompaction.ts`; the default is the real ones.
#[derive(Clone)]
pub struct KiloAcp {
    /// `makeKiloContextLimits({ cacheDir, instanceId })`.
    pub make_kilo_context_limits:
        Arc<dyn Fn(String, String) -> BoxFuture<'static, Arc<dyn KiloContextLimits>> + Send + Sync>,
    /// `contextWindowFromError`.
    pub context_window_from_error: Arc<dyn Fn(&str) -> Option<u64> + Send + Sync>,
    /// `promptErrorText`.
    pub prompt_error_text: Arc<dyn Fn(&Value) -> String + Send + Sync>,
    /// `makeKiloCompactionNormalizer`.
    pub make_kilo_compaction_normalizer: Arc<dyn Fn() -> KiloCompactionNormalizer + Send + Sync>,
}

impl Default for KiloAcp {
    fn default() -> Self {
        Self {
            make_kilo_context_limits: Arc::new(make_kilo_context_limits),
            context_window_from_error: Arc::new(context_window_from_error),
            prompt_error_text: Arc::new(prompt_error_text),
            make_kilo_compaction_normalizer: Arc::new(make_kilo_compaction_normalizer),
        }
    }
}

/// The services `makeAcpRegistryAdapterV2` reads besides those of the ACP adapter.
#[derive(Clone)]
pub struct AcpRegistryAdapterServices {
    pub catalog: Arc<dyn AcpRegistryCatalog>,
    pub runtime_coordinator: Option<AcpRegistryRuntimeCoordinator>,
    pub session_runtime: AcpSessionRuntimeLayer,
    pub kilo: KiloAcp,
}

/// Mistral Vibe's application rate-limit code, outside ACP.
const MISTRAL_VIBE_RATE_LIMITED: i64 = -31001;
const MISTRAL_VIBE_RETRYING: &str = "_session/retrying";

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum MistralVibeRetryCategory {
    RateLimited,
    ServerError,
    TimedOut,
    Connection,
    Unknown,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MistralVibeSessionRetrying {
    session_id: String,
    category: MistralVibeRetryCategory,
    detail: String,
}

/// Mistral Vibe (v2.25.5) reports SDK backoff through this ACP extension.
pub fn register_mistral_vibe_acp_extensions(
    context: AcpAdapterV2ExtensionContext<AcpRuntimeRef>,
) -> BoxFuture<'static, Result<(), AcpError>> {
    let report_provider_retry = Arc::clone(&context.report_provider_retry);
    let handler: AcpNotificationHandler = Arc::new(move |params| {
        let Ok(notice) = serde_json::from_value::<MistralVibeSessionRetrying>(params) else {
            let error = AcpError::invalid_extension_payload(
                MISTRAL_VIBE_RETRYING,
                "MistralVibeSessionRetrying",
            );
            return std::future::ready(Err(error)).boxed();
        };
        let failure = make_provider_failure(&ProviderFailureInput {
            message: Some(&notice.detail),
            class: Some(match notice.category {
                MistralVibeRetryCategory::RateLimited => {
                    OrchestrationV2ProviderFailureClass::UsageLimit
                }
                MistralVibeRetryCategory::Unknown => {
                    OrchestrationV2ProviderFailureClass::ProviderError
                }
                MistralVibeRetryCategory::ServerError
                | MistralVibeRetryCategory::TimedOut
                | MistralVibeRetryCategory::Connection => {
                    OrchestrationV2ProviderFailureClass::TransportError
                }
            }),
            retryable: Some(true),
            ..ProviderFailureInput::default()
        });
        report_provider_retry(AcpProviderRetryReport {
            session_id: notice.session_id,
            failure: json!(failure),
        })
        .map(Ok)
        .boxed()
    });
    async move {
        context
            .runtime
            .handle_ext_notification(MISTRAL_VIBE_RETRYING, handler)
            .await;
        Ok(())
    }
    .boxed()
}

/// `/\b<word>\b/`.
fn has_word(text: &str, word: &str) -> bool {
    let is_word =
        |byte: Option<&u8>| byte.is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_');
    let bytes = text.as_bytes();
    text.match_indices(word).any(|(start, _)| {
        let before = start.checked_sub(1).and_then(|index| bytes.get(index));
        !is_word(before) && !is_word(bytes.get(start + word.len()))
    })
}

/// `/<first>[ _-]?limit/`.
fn has_limit_phrase(text: &str, first: &str) -> bool {
    text.match_indices(first).any(|(start, _)| {
        let rest = &text[start + first.len()..];
        rest.strip_prefix([' ', '_', '-'])
            .unwrap_or(rest)
            .starts_with("limit")
    })
}

/// `QUOTA_ERROR_TEXT`. Registry agents (Kilo, Cline, …) relay their model API's quota error as a
/// plain internal error. An empty balance (402) never resets, so it stays a provider error.
fn is_quota_error_text(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    has_word(&message, "429")
        || message.contains("too many requests")
        || has_limit_phrase(&message, "rate")
        || has_limit_phrase(&message, "usage")
        || has_word(&message, "quota")
}

/// The thrown value as the JSON its failure text is read from.
fn cause_value(cause: &AcpCause) -> Value {
    cause
        .downcast_ref::<AcpError>()
        .map_or_else(|| json!({ "message": cause.to_string() }), acp_error_value)
}

/// `acpRegistryPromptFailure`.
pub fn acp_registry_prompt_failure(
    agent_id: &str,
    cause: &AcpCause,
) -> OrchestrationV2ProviderFailure {
    let value = cause_value(cause);
    let request_error = cause
        .downcast_ref::<AcpError>()
        .filter(|error| error.tag() == "AcpRequestError");
    let code = request_error.map(|error| error.code.to_string());
    let usage_limit = request_error.is_some_and(|error| {
        (agent_id == "mistral-vibe" && error.code == MISTRAL_VIBE_RATE_LIMITED)
            || is_quota_error_text(&error.error_message)
    });
    make_provider_failure(&ProviderFailureInput {
        cause: Some(&value),
        message: request_error.map(|error| error.error_message.as_str()),
        code: code.as_deref(),
        class: Some(if usage_limit {
            OrchestrationV2ProviderFailureClass::UsageLimit
        } else {
            OrchestrationV2ProviderFailureClass::ProviderError
        }),
        ..ProviderFailureInput::default()
    })
}

/// The `--thinking` level a runtime launches with, read from the selection of the session that
/// spawns it. Nothing is remembered on the provider instance, so two threads on one instance can
/// run at different levels.
pub fn cline_thinking_for_selection(
    selection: Option<&ModelSelection>,
    default_thinking: &str,
) -> String {
    let raw = selection
        .and_then(|selection| selection.options.as_ref())
        .and_then(|options| {
            options
                .iter()
                .find(|option| option.id == CLINE_THINKING_OPTION_ID)
        })
        .map(|option| &option.value);
    match raw {
        Some(OptionValue::String(level)) if CLINE_THINKING_LEVELS.contains(&level.as_str()) => {
            level.clone()
        }
        _ => default_thinking.to_owned(),
    }
}

fn custom_model_slugs(settings: &AcpRegistrySettings) -> Vec<String> {
    read_custom_model_entries(&Value::Array(settings.custom_models.clone()))
        .into_iter()
        .map(|entry| entry.slug)
        .collect()
}

/// `makeAcpRegistryRuntime`; `cline_thinking` is whether the agent is Cline.
fn make_acp_registry_runtime(
    settings: AcpRegistrySettings,
    environment: HashMap<String, String>,
    services: &AcpRegistryAdapterServices,
    cline_thinking: bool,
    kilo_limits: Option<Arc<dyn KiloContextLimits>>,
) -> MakeRuntime {
    let (catalog, session_runtime) = (
        Arc::clone(&services.catalog),
        Arc::clone(&services.session_runtime),
    );
    let (settings, environment) = (Arc::new(settings), Arc::new(environment));
    Arc::new(move |mut input| {
        let (catalog, session_runtime) = (Arc::clone(&catalog), Arc::clone(&session_runtime));
        let (settings, environment) = (Arc::clone(&settings), Arc::clone(&environment));
        let kilo_limits = kilo_limits.clone();
        async move {
            let launched = if cline_thinking {
                AcpRegistrySettings {
                    thinking: cline_thinking_for_selection(
                        Some(&input.model_selection),
                        &settings.thinking,
                    ),
                    ..(*settings).clone()
                }
            } else {
                (*settings).clone()
            };
            let resolved = catalog
                .resolve(&launched, &input.cwd, &environment)
                .await
                .map_err(|cause| acp_spawn_error(&settings.agent_id, cause.message()))?;
            let mut spawn = resolved.spawn;
            if let Some(process_environment) = input.process_environment.take() {
                spawn
                    .env
                    .get_or_insert_default()
                    .extend(process_environment);
            }
            // Kilo learns the context windows its config leaves out, so it compacts before
            // overflowing.
            if let Some(kilo_limits) = kilo_limits {
                let learned = kilo_limits.environment_for(spawn.clone()).await;
                if !learned.is_empty() {
                    if spawn.env.is_none() {
                        // Without an env of its own the child inherits the host's; keep that.
                        spawn.extend_env = Some(true);
                    }
                    spawn.env.get_or_insert_default().extend(learned);
                }
            }
            let auth_method_id = Some(settings.auth_method_id.clone());
            session_runtime(AcpSessionRuntimeOptions {
                auth_method_id: auth_method_id.filter(|id| !id.is_empty()),
                custom_models: Some(custom_model_slugs(&settings)),
                ..AcpSessionRuntimeOptions::from_adapter_input(input, spawn)
            })
            .await
        }
        .boxed()
    })
}

/// `new AcpSpawnError({ command: agentId || ACP_REGISTRY_PROVIDER, cause })`.
fn acp_spawn_error(agent_id: &str, cause: &str) -> AcpError {
    let command = if agent_id.is_empty() {
        ACP_REGISTRY_PROVIDER
    } else {
        agent_id
    };
    AcpError::spawn(Some(command), cause)
}

/// `MULTI_SESSION_ACP_AGENT_IDS`: registry agents verified to run many `session/new` sessions on
/// one connection, so their sessions share processes. Sharing drops traffic for sessions the agent
/// never named; Kilo (matched by `isKilo`) reports only the sessions ACP opened, never its
/// subagents'.
const MULTI_SESSION_ACP_AGENT_IDS: [&str; 0] = [];

/// `isHermes`, over the `initialize` result.
fn is_hermes(initialize_result: &Value) -> bool {
    initialize_result["agentInfo"]["name"] == "hermes-agent"
}

/// Whether a local source launches one of `names`, `<name>.exe` or `<name>.cmd`.
fn runs_local_command(settings: &AcpRegistrySettings, names: &[&str]) -> bool {
    let command = settings.command_path.to_ascii_lowercase();
    let file_name = command.rsplit(['/', '\\']).next().unwrap_or_default();
    let name = file_name
        .strip_suffix(".exe")
        .or_else(|| file_name.strip_suffix(".cmd"))
        .unwrap_or(file_name);
    is_local_acp_source(&settings.source) && names.contains(&name)
}

/// An `AcpAdapterV2SubagentUpdate` that its extractor returns as JSON.
pub(crate) fn subagent_update(update: &Value) -> Option<AcpAdapterV2SubagentUpdate> {
    let string = |key: &str| update[key].as_str().map(str::to_owned);
    Some(AcpAdapterV2SubagentUpdate {
        native_task_id: string("nativeTaskId")?,
        prompt: string("prompt")?,
        title: string("title"),
        model: string("model"),
        status: match update["status"].as_str()? {
            "running" => AcpSubagentUpdateStatus::Running,
            "completed" => AcpSubagentUpdateStatus::Completed,
            "failed" => AcpSubagentUpdateStatus::Failed,
            _ => return None,
        },
        child_session_id: string("childSessionId"),
        result: string("result"),
        suppress_normal_tool: update["suppressNormalTool"] != false,
    })
}

fn droid_elicitation_form(request: &Value) -> Option<AcpExtractedElicitationForm> {
    let (questions, respond) = extract_droid_elicitation_form(request)?;
    Some(AcpExtractedElicitationForm {
        questions,
        respond: Box::new(move |answers| respond(&Value::Object(answers.clone()))),
    })
}

fn omp_elicitation_form(request: &Value) -> Option<AcpExtractedElicitationForm> {
    let (questions, respond) = extract_omp_elicitation_form(request)?;
    Some(AcpExtractedElicitationForm { questions, respond })
}

fn open_code_elicitation_form(request: &Value) -> Option<AcpExtractedElicitationForm> {
    let form = extract_open_code_elicitation_form(request)?;
    Some(AcpExtractedElicitationForm {
        questions: form.questions.iter().map(|item| json!(item)).collect(),
        respond: Box::new(move |answers| json!(form.respond(answers))),
    })
}

/// `watchPromptOutcome` over `makeKimiPromptOutcomeWatch(KIMI_CODE_HOME)`.
fn watch_kimi_prompt_outcome(home: Option<String>) -> AcpTask<String, PromptOutcomeCheck> {
    Arc::new(move |session_id| {
        let check = make_kimi_prompt_outcome_watch(home.as_deref()).watch(&session_id);
        // The adapter checks the outcome of a prompt once.
        let check = Mutex::new(Some(check));
        let outcome: PromptOutcomeCheck = Arc::new(move |result, _| {
            let check = check.lock().unwrap_or_else(PoisonError::into_inner).take();
            async move {
                let stop_reason = result["stopReason"].as_str().unwrap_or_default();
                let failure = check?.check(stop_reason).await?;
                Some(AcpPromptOutcomeFailure {
                    failure,
                    thread_disposition: ThreadDisposition::Reusable,
                    resume_with: None,
                })
            }
            .boxed()
        });
        std::future::ready(outcome).boxed()
    })
}

fn live_configuration_value(configuration: &AcpRegistryLiveConfiguration) -> Value {
    let mut value = json!({
        "models": configuration.models,
        "configOptions": configuration.config_options,
    });
    if let Some(current_model_id) = &configuration.current_model_id {
        value["currentModelId"] = json!(current_model_id);
    }
    if let Some(model_option_ids) = &configuration.model_option_ids {
        value["modelOptionIds"] = json!(model_option_ids);
    }
    if let Some(from_select) = configuration.models_from_model_select {
        value["modelsFromModelSelect"] = json!(from_select);
    }
    value
}

/// The reasoning levels of a live configuration, as `ProviderOptionSelection`s.
fn reasoning_defaults(configuration: Option<&Value>) -> Vec<Value> {
    configuration
        .and_then(|configuration| configuration["configOptions"].as_array())
        .into_iter()
        .flatten()
        .filter(|option| option["type"] == "select" && option["role"] == "reasoning")
        .filter(|option| option["currentValue"].is_string())
        .map(|option| json!({ "id": option["id"], "value": option["currentValue"] }))
        .collect()
}

/// The flavor members that `AcpRegistryRuntimeCoordinator` backs.
fn coordinate(
    flavor: &mut AcpSessionFlavor,
    coordinator: &AcpRegistryRuntimeCoordinator,
    instance_id: &str,
    startup_key: String,
    is_kilo: bool,
    is_copilot: bool,
) {
    let shared = || (coordinator.clone(), Arc::<str>::from(instance_id));
    let (runtime_coordinator, id) = shared();
    flavor.on_available_commands_update = Some(Arc::new(move |mut commands| {
        let (runtime_coordinator, id) = (runtime_coordinator.clone(), Arc::clone(&id));
        async move {
            if is_kilo {
                commands.push(kilo_compact_command());
            }
            let commands = json!(normalize_acp_registry_commands(&commands));
            runtime_coordinator
                .publish_available_commands(&id, commands)
                .await;
        }
        .boxed()
    }));
    if is_copilot {
        // A new Copilot session starts at its own effort, not the one the composer shows.
        let (runtime_coordinator, id) = shared();
        flavor.unset_option_defaults = Some(Arc::new(move || {
            let (runtime_coordinator, id) = (runtime_coordinator.clone(), Arc::clone(&id));
            async move {
                reasoning_defaults(
                    runtime_coordinator
                        .get_live_configuration(&id)
                        .await
                        .as_ref(),
                )
            }
            .boxed()
        }));
    }
    let (runtime_coordinator, id) = shared();
    flavor.on_session_configuration_update =
        Some(Arc::new(move |config_options, mode_state, model_state| {
            let (runtime_coordinator, id) = (runtime_coordinator.clone(), Arc::clone(&id));
            async move {
                let configuration = normalize_acp_registry_live_configuration(
                    &Value::Array(config_options),
                    mode_state.as_ref(),
                    model_state.as_ref(),
                );
                runtime_coordinator
                    .publish_live_configuration(&id, live_configuration_value(&configuration))
                    .await;
            }
            .boxed()
        }));
    let (runtime_coordinator, id) = shared();
    flavor.on_url_elicitation = Some(Arc::new(move |request| {
        let (runtime_coordinator, id) = (runtime_coordinator.clone(), Arc::clone(&id));
        async move {
            let Some(url) = normalize_acp_registry_web_url(&request.url) else {
                return false;
            };
            if js_trim(&request.elicitation_id).is_empty() {
                return false;
            }
            let action = AcpRegistryUrlAuthAction {
                elicitation_id: bounded_text(&request.elicitation_id, 256),
                url,
                message: bounded_text(&request.message, 1_024),
            };
            runtime_coordinator
                .request_url_authentication(&id, json!(action))
                .await
        }
        .boxed()
    }));
    let runtime_coordinator = coordinator.clone();
    flavor.with_runtime_startup = Some(Arc::new(move |startup| {
        let (runtime_coordinator, startup_key) = (runtime_coordinator.clone(), startup_key.clone());
        async move {
            // The adapter keeps the startup's own result; the coordinator needs only whether it
            // succeeded.
            let _: Result<(), ()> = runtime_coordinator
                .with_foreground_startup(&startup_key, move || {
                    startup.map(|started| started.then_some(()).ok_or(()))
                })
                .await;
        }
        .boxed()
    }));
}

/// The flavor `makeAcpRegistryAdapterV2` hands to `makeAcpAdapterV2`.
pub async fn make_acp_registry_flavor(
    options: &AcpRegistryAdapterV2Options,
    services: &AcpRegistryAdapterServices,
) -> AcpSessionFlavor {
    let settings = &options.settings;
    let is_local = is_local_acp_source(&settings.source);
    let registry_agent_id = if is_local { "" } else { &settings.agent_id };
    let is_agent = |id: &str, commands: &[&str]| {
        registry_agent_id == id || runs_local_command(settings, commands)
    };
    let is_cline = is_cline_acp_registry_agent(&ClineAgentInput {
        agent_id: registry_agent_id,
        command: &settings.command_path,
        args: &settings.command_args,
        display_name: options.display_name.as_deref().unwrap_or_default(),
    });
    let is_devin = registry_agent_id == "devin";
    // Kilo puts each MCP server's `instructions` in its system prompt (`<mcp_instructions>`).
    let is_kilo = is_kilo_acp_agent(settings);
    let is_antigravity_cli = runs_local_command(settings, &["agy"]);
    let is_omp = runs_local_command(settings, &["omp"]);
    let is_open_code =
        registry_agent_id == "opencode-v2" || is_agent("opencode", &["opencode", "opencode-v2"]);
    // Local installs launch the `copilot` binary directly with no registry id.
    let is_copilot = is_agent("github-copilot-cli", &["copilot"]);
    let is_kimi = is_agent("kimi-code", &["kimi"]);
    let is_claude = is_agent("claude-acp", &["claude-agent-acp"]);
    let is_droid = is_agent("factory-droid", &["droid", "factory-droid"]);
    let is_glm = is_agent("glm-acp-agent", &["glm", "glm-acp-agent"]);
    let is_vibe = is_agent(
        "mistral-vibe",
        &["vibe", "vibe-acp", "mistral-vibe", "mistral-vibe-acp"],
    );
    let kilo_limits = match &options.context_limits_cache_dir {
        Some(cache_dir) if is_kilo => {
            let make = &services.kilo.make_kilo_context_limits;
            Some(make(cache_dir.clone(), options.instance_id.clone()).await)
        }
        _ => None,
    };
    let make_runtime = options.make_runtime.clone().unwrap_or_else(|| {
        let mut environment = options.environment.clone();
        if is_claude {
            environment
                .entry("CLAUDE_AGENT_ACP_EXPERIMENTAL_V2".to_owned())
                .or_insert_with(|| "1".to_owned());
        }
        make_acp_registry_runtime(
            settings.clone(),
            environment,
            services,
            is_cline,
            kilo_limits.clone(),
        )
    });

    let mut capabilities = acp_provider_capabilities_v2();
    if is_copilot {
        // Cancelling a Copilot prompt also kills the background agents it started.
        capabilities["turns"]["supportsSteeringByInterruptRestart"] = json!(false);
    } else if is_kilo {
        capabilities["tools"]["readsMcpServerInstructions"] = json!(true);
    }
    let mut flavor =
        AcpSessionFlavor::new(ACP_REGISTRY_PROVIDER.to_owned(), capabilities, make_runtime);
    flavor.custom_models = Some(custom_model_slugs(settings));
    if is_kilo {
        flavor.supports_compaction = true;
        flavor.normalize_session_update = Some((services.kilo.make_kilo_compaction_normalizer)());
    } else {
        flavor.compact_via_advertised_command = true;
    }
    // Inert until the multi-session ACP runtime reads this capability.
    if settings.source == "m3-native" && M3_NATIVE_SUPPORTS_MULTIPLE_SESSIONS {
        flavor.supports_multiple_sessions_per_process = true;
        // The host keeps the cwd and MCP servers per session, so one folder can share a process.
        flavor.shared_process_needs_distinct_directories = Some(false);
    }
    if is_cline {
        // Cline titles a task from the start of the first prompt, so its user request must come
        // before the injected instruction block.
        flavor.user_request_before_instructions = true;
        // `--thinking` is a launch flag, so picking a level restarts the runtime and the generic
        // ACP option loop must not try to send this synthetic id.
        flavor.owned_model_option_ids = Some(vec![CLINE_THINKING_OPTION_ID.to_owned()]);
        let default_thinking = settings.thinking.clone();
        flavor.selection_requires_runtime_restart = Some(Arc::new(move |previous, next| {
            cline_thinking_for_selection(Some(previous), &default_thinking)
                != cline_thinking_for_selection(Some(next), &default_thinking)
        }));
    }
    flavor.wake_on_detached_request = is_antigravity_cli;
    flavor.reply_ends_with_usage_update = is_antigravity_cli;
    flavor.prompt_failure = Some({
        let agent_id = if is_vibe {
            "mistral-vibe"
        } else {
            registry_agent_id
        };
        let agent_id = agent_id.to_owned();
        Arc::new(move |cause| acp_registry_prompt_failure(&agent_id, cause))
    });
    if is_droid {
        flavor.extract_elicitation_form = Some(Arc::new(droid_elicitation_form));
    } else if is_omp {
        flavor.extract_elicitation_form = Some(Arc::new(omp_elicitation_form));
    } else if is_open_code {
        flavor.extract_elicitation_form = Some(Arc::new(open_code_elicitation_form));
    }
    // glm-acp-agent is the one agent whose per-turn usage a live probe has verified.
    flavor.reports_per_turn_prompt_usage = is_glm;
    if is_kimi {
        let home = options.environment.get("KIMI_CODE_HOME").cloned();
        flavor.watch_prompt_outcome = Some(watch_kimi_prompt_outcome(home));
    }
    if is_vibe {
        flavor.register_extensions = Some(Arc::new(register_mistral_vibe_acp_extensions));
    }
    if is_claude {
        flavor.follow_agent_work_state = true;
        flavor.extract_subagent_update = Some(Arc::new(extract_claude_subagent_update));
        flavor.is_provisional_subagent_tool = Some(Arc::new(is_claude_provisional_subagent_tool));
        flavor.extract_subagent_session_event =
            Some(Arc::new(extract_claude_subagent_session_event));
    }
    // Hermes replies on the root session when a background process it started exits; no prompt
    // response follows, so the continuation ends on the deferred-finalize debounce. Hermes is not
    // in the public registry and may run through a wrapper, so only its initialize reply identifies
    // it. agy does the same and is known by its command.
    let wakes_itself = || {
        AcpNegotiatedFlag::Negotiated(Arc::new(move |initialize_result| {
            is_antigravity_cli || is_hermes(initialize_result)
        }))
    };
    flavor.enable_post_settle_continuation = Some(wakes_itself());
    flavor.defer_finalize_for_background_work = Some(wakes_itself());
    if is_devin {
        flavor.client_capabilities_meta = Some(json!({
            "cognition.ai/subagentSupport": true,
            "cognition.ai/messageGrouping": true,
        }));
        flavor.normalize_session_update = Some(Arc::new(|notification| {
            vec![normalize_devin_session_update(&notification)]
        }));
        flavor.normalize_tool_call = Some(Arc::new(normalize_devin_tool_call));
        flavor.extract_subagent_update = Some(Arc::new(|tool: &AcpToolCallState| {
            subagent_update(&extract_devin_subagent_update(tool)?)
        }));
        flavor.answerable_permission_options = Some(Arc::new(devin_answerable_permission_options));
    }
    if is_copilot {
        let routing = Arc::new(Mutex::new(make_copilot_subagent_routing()));
        flavor.client_capabilities_meta = Some(copilot_client_capabilities_meta.clone());
        flavor.defer_mcp_tools = Some(true);
        let registered = Arc::clone(&routing);
        flavor.register_extensions = Some(Arc::new(move |context| {
            register_copilot_extensions(&registered, context)
        }));
        flavor.normalize_session_update = Some(Arc::new(move |notification| {
            let mut routing = routing.lock().unwrap_or_else(PoisonError::into_inner);
            vec![routing.normalize_session_update(&notification)]
        }));
        flavor.extract_subagent_update = Some(Arc::new(|tool: &AcpToolCallState| {
            subagent_update(&extract_copilot_subagent_update(&tool.to_json())?)
        }));
        flavor.restart_runtime_after_prompt_error = Some(Arc::new(|cause| {
            is_copilot_lost_session_error(&cause_value(cause))
        }));
        // A finished background agent wakes the root after assistant.idle settled the run.
        flavor.enable_post_settle_continuation = Some(AcpNegotiatedFlag::Fixed(true));
        // session/new reports a built-in default, not the model Copilot runs
        // (github/copilot-cli#5363).
        flavor.always_set_model = true;
    }
    // Copilot CLI 1.0.105 rejects stdio MCP servers from the client, and Command Code cannot start
    // the stdio bridge on Windows (it spawns MCP commands through cmd.exe, which splits the
    // unquoted "Ortres (Beta).exe" path). Both take T3's MCP endpoint over ACP HTTP. Kilo takes it
    // too: an HTTP server needs no bridge process per session.
    let transport_settings = server_mcp_transport::AcpRegistrySettings {
        source: settings.source.clone(),
        agent_id: settings.agent_id.clone(),
        command_path: settings.command_path.clone(),
        command_args: settings.command_args.clone(),
    };
    flavor.mcp_over_http = Some(
        is_copilot
            || is_kilo
            || server_mcp_transport::prefers_http_mcp_transport(&transport_settings),
    );
    if is_kilo || MULTI_SESSION_ACP_AGENT_IDS.contains(&registry_agent_id) {
        flavor.supports_multiple_sessions_per_process = true;
    }
    if let Some(kilo_limits) = kilo_limits {
        // A refusal naming the model's real window is kept for the next Kilo process.
        let kilo = services.kilo.clone();
        flavor.observe_prompt_error = Some(Arc::new(move |error, selection| {
            let text = (kilo.prompt_error_text)(&cause_value(error));
            if let (Some(context), Some(selection)) =
                ((kilo.context_window_from_error)(&text), selection)
            {
                kilo_limits.learn(&selection.model, context);
            }
        }));
    }
    if let Some(runtime_coordinator) = &services.runtime_coordinator {
        let startup_key = if is_local {
            format!("local:{}", options.instance_id)
        } else {
            registry_agent_id.to_owned()
        };
        coordinate(
            &mut flavor,
            runtime_coordinator,
            &options.instance_id,
            startup_key,
            is_kilo,
            is_copilot,
        );
    }
    flavor.assert_complete = options.assert_complete.clone();
    flavor
}

/// `makeAcpRegistryAdapterV2`.
pub async fn make_acp_registry_adapter_v2(
    options: AcpRegistryAdapterV2Options,
    services: &AcpRegistryAdapterServices,
    adapter_services: AcpAdapterV2Services,
) -> AcpAdapterV2 {
    let flavor = make_acp_registry_flavor(&options, services).await;
    // Devin runs commands through client terminals and has no ask mode over ACP to fall back on.
    let is_devin =
        !is_local_acp_source(&options.settings.source) && options.settings.agent_id == "devin";
    make_acp_adapter_v2(
        AcpSessionOptions {
            instance_id: options.instance_id,
            flavor: Arc::new(flavor),
            self_invocation: options.self_invocation,
            client_terminals: is_devin.then_some(AcpAdapterV2ClientTerminals {
                environment: Some(options.environment),
                shell_commands: Some(true),
            }),
            native_logging: options.native_logging,
            continuation_requests: options.continuation_requests,
            test_hooks: None,
        },
        adapter_services,
    )
    .await
}

/// `create` of `AcpRegistryAdapterV2Driver`. Nothing in it can fail here, so it has no
/// `ProviderAdapterDriverCreateError`. `services.session_runtime` wins over the driver's.
pub async fn create_acp_registry_adapter_v2(
    input: &ProviderDriverCreateInput<AcpRegistrySettings>,
    driver: &AcpDriverServices,
    services: &AcpRegistryAdapterServices,
    continuation_requests: AcpCallback<ProviderContinuationRequest>,
) -> AcpAdapterV2 {
    make_acp_registry_adapter_v2(
        AcpRegistryAdapterV2Options {
            instance_id: input.instance_id.clone(),
            settings: AcpRegistrySettings {
                enabled: input.enabled,
                ..input.config.clone()
            },
            display_name: input.display_name.clone(),
            environment: driver.merge_environment(&input.environment),
            self_invocation: driver.self_invocation.clone(),
            native_logging: Some(driver.native_logging(ACP_REGISTRY_PROVIDER)),
            make_runtime: None,
            continuation_requests: Some(continuation_requests),
            assert_complete: None,
            context_limits_cache_dir: Some(driver.adapter.paths.provider_status_cache_dir.clone()),
        },
        services,
        driver.adapter.clone(),
    )
    .await
}

#[cfg(test)]
#[path = "adapter_tests.rs"]
mod adapter_tests;
