//! What the Codex adapter sends to the app-server and the records it builds from the answers.

use std::collections::HashSet;
use std::sync::LazyLock;

use ortres_orchestration::model_switch::model_selections_equal;
use ortres_provider::claude_model_catalog::ServerProviderModel;
use ortres_provider::claude_query_runner::AGENT_THREAD_ENV;
use ortres_provider::codex_developer_instructions::{
    CodexRuntimeInfo, T3CodeToolAvailability, build_codex_additional_context,
};
use ortres_provider::codex_models::codex_default_reasoning_effort_override;
use ortres_provider::provider_adapter_input::{
    ProviderAdapterV2AppContextEntry, ProviderAdapterV2RuntimePolicy, RuntimeMode,
};
use ortres_provider::provider_core::server_id_allocator::derive;
use ortres_provider::provider_core::server_library_assets::LibraryMcpSelection;
use ortres_provider::provider_options::{ModelSelection, get_model_selection_string_option_value};
use ortres_provider::runtime_instructions::{RuntimePolicyFolders, build_workspace_instructions};
use ortres_provider::server_mcp_session::McpProviderSessionConfig;
use ortres_shared::host_process::working_directory;
use regex::Regex;
use serde_json::{Map, Value, json};

use super::{CODEX_PROVIDER, CodexFailure, codex_timestamp};
use crate::codex_model_options::get_codex_service_tier_option_value;

/// `CODEX_CLIENT_CAPABILITIES`.
pub(super) fn codex_client_capabilities() -> Value {
    json!({
        "experimentalApi": true,
        "optOutNotificationMethods": ["turn/diff/updated"],
        "extensions": {
            "io.modelcontextprotocol/ui": { "mimeTypes": ["text/html;profile=mcp-app"] },
        },
    })
}

/// `normalizeCodexThreadLoadModelSelection`: Codex applies effort on turn/start; resume discards
/// its pinned request effort.
pub fn normalize_codex_thread_load_model_selection(
    mut selection: ModelSelection,
) -> ModelSelection {
    selection.options = selection
        .options
        .map(|options| {
            options
                .into_iter()
                .filter(|option| option.id != "reasoningEffort")
                .collect::<Vec<_>>()
        })
        .filter(|options| !options.is_empty());
    selection
}

/// `canReuseCodexContextUsage`: reasoning-effort changes preserve the tokenizer and context
/// window; other changes need a fresh usage sample.
pub fn can_reuse_codex_context_usage(previous: &ModelSelection, next: &ModelSelection) -> bool {
    let comparable = |selection: &ModelSelection| {
        let selection = normalize_codex_thread_load_model_selection(selection.clone());
        serde_json::to_value(selection)
            .and_then(serde_json::from_value)
            .ok()
    };
    match (comparable(previous), comparable(next)) {
        (Some(previous), Some(next)) => model_selections_equal(&previous, &next),
        _ => false,
    }
}

/// `codexProviderTurnTokenUsage`.
pub fn codex_provider_turn_token_usage(token_usage: &Value, updated_at: &str) -> Value {
    let last = |field: &str| token_usage["last"][field].as_i64().unwrap_or(0).max(0);
    json!({
        "usedTokens": last("totalTokens"),
        "maxTokens": token_usage["modelContextWindow"],
        "inputTokens": last("inputTokens"),
        "cachedInputTokens": last("cachedInputTokens"),
        "outputTokens": last("outputTokens"),
        "reasoningOutputTokens": last("reasoningOutputTokens"),
        "updatedAt": updated_at,
    })
}

/// `codexCapabilities` over `CodexProviderCapabilitiesV2`. A shared app-server holds the first
/// thread's gateway credential in its environment, so a linked instance opens one per thread.
pub fn codex_capabilities(linked_to_inference_server: bool) -> Value {
    json!({
        "sessions": {
            "supportsMultipleProviderThreadsPerSession": !linked_to_inference_server,
            "supportsModelSwitchInSession": true,
            "supportsProviderSwitchingViaHandoff": true,
            "supportsRuntimeModeSwitchInSession": true,
            "pendingRequestsSurviveRestart": false,
        },
        "threads": {
            "canCreateEmptyThread": true,
            "canReadThreadSnapshot": true,
            "canRollbackThread": true,
            "canForkThread": true,
            "canForkFromTurn": true,
            "canForkWhileSourceRunning": true,
            "canForkFromSubagentThread": true,
            "exposesNativeThreadId": true,
        },
        "turns": {
            "exposesNativeTurnId": true,
            "emitsTurnStarted": true,
            "emitsTurnCompleted": true,
            "supportsInterrupt": true,
            "supportsNativeResume": true,
            "supportsActiveSteering": true,
            "activeSteeringDuringCompaction": true,
            "supportsSteeringByInterruptRestart": true,
            "supportsQueuedMessages": true,
            "terminalStatusQuality": "strong",
        },
        "streaming": {
            "streamsAssistantText": true,
            "streamsReasoning": true,
            "streamsToolOutput": true,
            "streamsPlanText": true,
            "emitsMessageCompleted": true,
        },
        "tools": {
            "exposesToolItemIds": true,
            "emitsToolStarted": true,
            "emitsToolCompleted": true,
            "emitsToolOutput": true,
            "supportsMcpTools": true,
            "supportsDynamicToolCallbacks": true,
        },
        "approvals": {
            "supportsCommandApproval": true,
            "supportsFileReadApproval": true,
            "supportsFileChangeApproval": true,
            "supportsApplyPatchApproval": true,
            "approvalsHaveNativeRequestIds": true,
            "approvalCallbacksAreLiveOnly": true,
            "approvalsCanOriginateFromSubagents": true,
        },
        "planning": {
            "emitsPlanUpdated": true,
            "emitsTodoList": true,
            "emitsProposedPlan": true,
            "supportsStructuredQuestions": true,
            "planDeltasHaveItemIds": true,
        },
        "subagents": {
            "supportsSubagents": true,
            "exposesSubagentThreadIds": true,
            "emitsSubagentLifecycle": true,
            "canWaitForSubagents": true,
            "canCloseSubagents": true,
            "canForkSubagentThread": true,
        },
        "context": {
            "acceptsSystemContext": true,
            "acceptsDeveloperContext": true,
            "acceptsSyntheticUserContext": true,
            "canGenerateSummaries": true,
            "canConsumeHandoffSummaries": true,
            "supportsDeltaHandoff": true,
            "supportsFullThreadHandoff": true,
            "maxRecommendedHandoffChars": null,
        },
        "checkpointing": {
            "appCanCheckpointFilesystem": true,
            "supportsNestedCheckpointScopes": true,
            "providerCanRollbackConversation": true,
            "providerRollbackReturnsSnapshot": true,
            "providerCanReadConversationSnapshot": true,
        },
        "identity": {
            "nativeThreadIds": "strong",
            "nativeTurnIds": "strong",
            "nativeItemIds": "strong",
            "nativeRequestIds": "strong",
        },
        "runtimePolicy": { "enforcement": "native" },
    })
}

struct TurnDefaults {
    approval_policy: Value,
    approvals_reviewer: &'static str,
    sandbox_policy: Value,
}

/// `codexRuntimeModeTurnDefaults`.
fn codex_runtime_mode_turn_defaults(runtime_mode: RuntimeMode) -> TurnDefaults {
    let (approval_policy, approvals_reviewer, sandbox) = match runtime_mode {
        RuntimeMode::ApprovalRequired => (json!("untrusted"), "user", "readOnly"),
        RuntimeMode::AutoAcceptEdits => (json!("on-request"), "user", "workspaceWrite"),
        RuntimeMode::Auto => (json!("on-request"), "auto_review", "workspaceWrite"),
        RuntimeMode::FullAccess => (
            // `never` also rejects browser and app access prompts before the client sees them.
            json!({
                "granular": {
                    "mcp_elicitations": true,
                    "request_permissions": false,
                    "rules": false,
                    "sandbox_approval": false,
                    "skill_approval": false,
                },
            }),
            "user",
            "dangerFullAccess",
        ),
    };
    TurnDefaults {
        approval_policy,
        approvals_reviewer,
        sandbox_policy: json!({ "type": sandbox }),
    }
}

/// `codexCyberAccess`' result: the model offers Cyber Access.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexCyberAccess {
    pub default_program: Option<String>,
}

/// `codexReasoningEffort`: the selected effort, else the model catalog default, else the built-in
/// override. A custom model has no default effort.
pub fn codex_reasoning_effort(
    models: &[ServerProviderModel],
    model_selection: &ModelSelection,
) -> Option<String> {
    get_model_selection_string_option_value(Some(model_selection), "reasoningEffort")
        .or_else(|| {
            let capabilities = models
                .iter()
                .find(|candidate| candidate.slug == model_selection.model)?
                .capabilities
                .as_ref()?;
            let descriptor = capabilities["optionDescriptors"]
                .as_array()?
                .iter()
                .find(|candidate| candidate["id"] == "reasoningEffort")?;
            (descriptor["type"] == "select")
                .then(|| descriptor["currentValue"].as_str().map(str::to_owned))
                .flatten()
        })
        .or_else(|| {
            codex_default_reasoning_effort_override(&model_selection.model).map(str::to_owned)
        })
}

/// `codexCyberAccess`.
pub(super) fn codex_cyber_access(
    models: &[ServerProviderModel],
    model: &str,
) -> Option<CodexCyberAccess> {
    let capabilities = models
        .iter()
        .find(|candidate| candidate.slug == model)?
        .capabilities
        .as_ref()?;
    let descriptor = capabilities["optionDescriptors"]
        .as_array()?
        .iter()
        .find(|candidate| candidate["id"] == "cyberAccessProgram")?;
    (descriptor["type"] == "select").then(|| CodexCyberAccess {
        default_program: descriptor["currentValue"].as_str().map(str::to_owned),
    })
}

/// The input of `buildCodexTurnStartParams`.
#[derive(Clone, Copy)]
pub struct CodexTurnStartInput<'a> {
    pub native_thread_id: &'a str,
    pub codex_input: &'a [Value],
    pub runtime_policy: &'a ProviderAdapterV2RuntimePolicy,
    pub model_selection: &'a ModelSelection,
    /// The published models, for the selected model's default reasoning effort.
    pub models: &'a [ServerProviderModel],
    /// `hasT3Mcp`, with the tools that server offers.
    pub t3_mcp: Option<T3CodeToolAvailability>,
    /// ChatGPT token sharing does not accept service tiers.
    pub omit_service_tier: bool,
    pub app_context: &'a [ProviderAdapterV2AppContextEntry],
    /// Set only for a model that offers Cyber Access; custom models never do.
    pub cyber_access: Option<&'a CodexCyberAccess>,
    /// The user's `model_reasoning_summary` from the Codex config, when set.
    pub configured_reasoning_summary: Option<&'a Value>,
}

/// `Schema.Struct` with only boolean fields: the known ones, or `None` when one is not a boolean or
/// a required one is missing.
fn boolean_fields(
    source: &Value,
    required: &[&str],
    optional: &[&str],
) -> Option<Map<String, Value>> {
    let source = source.as_object()?;
    if required.iter().any(|key| !source.contains_key(*key)) {
        return None;
    }
    let mut fields = Map::new();
    for key in required.iter().chain(optional) {
        if let Some(value) = source.get(*key) {
            fields.insert((*key).to_owned(), json!(value.as_bool()?));
        }
    }
    Some(fields)
}

/// `decodeTurnApprovalPolicy`: `None` for a policy the app-server's schema refuses.
fn decode_approval_policy(policy: &Value) -> Option<Value> {
    match policy {
        Value::Null => Some(Value::Null),
        Value::String(name) => {
            matches!(name.as_str(), "untrusted" | "on-request" | "never").then(|| policy.clone())
        }
        _ => {
            let granular = boolean_fields(
                policy.get("granular")?,
                &["mcp_elicitations", "rules", "sandbox_approval"],
                &["request_permissions", "skill_approval"],
            )?;
            Some(json!({ "granular": granular }))
        }
    }
}

/// `decodeTurnSandboxPolicy`: `None` for a policy the app-server's schema refuses.
fn decode_sandbox_policy(policy: &Value) -> Option<Value> {
    if policy.is_null() {
        return Some(Value::Null);
    }
    let kind = policy.get("type")?.as_str()?;
    let mut fields = match kind {
        "dangerFullAccess" => Map::new(),
        "readOnly" => boolean_fields(policy, &[], &["networkAccess"])?,
        "externalSandbox" => {
            let mut fields = Map::new();
            if let Some(access) = policy.get("networkAccess") {
                if !matches!(access.as_str(), Some("restricted" | "enabled")) {
                    return None;
                }
                fields.insert("networkAccess".to_owned(), access.clone());
            }
            fields
        }
        "workspaceWrite" => {
            let mut fields = boolean_fields(
                policy,
                &[],
                &["excludeSlashTmp", "excludeTmpdirEnvVar", "networkAccess"],
            )?;
            if let Some(roots) = policy.get("writableRoots") {
                if !roots.as_array()?.iter().all(Value::is_string) {
                    return None;
                }
                fields.insert("writableRoots".to_owned(), roots.clone());
            }
            fields
        }
        _ => return None,
    };
    fields.insert("type".to_owned(), json!(kind));
    Some(Value::Object(fields))
}

/// The `model_reasoning_summary` of a `config/read` answer, when the schema knows it.
pub(super) fn configured_reasoning_summary(answer: &Value) -> Option<Value> {
    let summary = &answer["config"]["model_reasoning_summary"];
    matches!(
        summary.as_str(),
        Some("auto" | "concise" | "detailed" | "none")
    )
    .then(|| summary.clone())
}

/// `buildCodexTurnStartParams`. A policy the app-server's schema refuses must not reach Codex.
pub fn build_codex_turn_start_params(
    input: &CodexTurnStartInput<'_>,
) -> Result<Value, CodexFailure> {
    let policy = input.runtime_policy;
    let defaults = codex_runtime_mode_turn_defaults(policy.runtime_mode);
    let approval_policy = match &policy.approval_policy {
        None => defaults.approval_policy,
        Some(policy) => {
            decode_approval_policy(policy).ok_or(CodexFailure::InvalidPolicy("approval policy"))?
        }
    };
    let mut sandbox_policy = match &policy.sandbox_policy {
        None => defaults.sandbox_policy,
        Some(policy) => {
            decode_sandbox_policy(policy).ok_or(CodexFailure::InvalidPolicy("sandbox policy"))?
        }
    };
    let extra_roots = policy
        .workspace
        .as_ref()
        .map_or(&[][..], |workspace| workspace.extra_roots.as_slice());
    if sandbox_policy["type"] == "workspaceWrite" && !extra_roots.is_empty() {
        let mut seen = HashSet::new();
        let roots: Vec<Value> = sandbox_policy["writableRoots"]
            .as_array()
            .into_iter()
            .flatten()
            .cloned()
            .chain(extra_roots.iter().map(|root| json!(root)))
            .filter(|root| seen.insert(root.to_string()))
            .collect();
        sandbox_policy["writableRoots"] = json!(roots);
    }
    let model = input.model_selection.model.as_str();
    let option = |id| get_model_selection_string_option_value(Some(input.model_selection), id);
    // Without an explicit effort Codex falls back to config.toml, which may name one the model
    // rejects.
    let effort = codex_reasoning_effort(input.models, input.model_selection);
    let service_tier = if input.omit_service_tier {
        None
    } else {
        let selection = serde_json::to_value(input.model_selection).ok();
        Some(
            get_codex_service_tier_option_value(selection.as_ref())
                .unwrap_or_else(|| "default".to_owned()),
        )
    };
    // A chosen program goes as is, even one the model lacks, so Codex rejects it visibly.
    let cyber_access_program = input.cyber_access.and_then(|access| {
        [option("cyberAccessProgram"), access.default_program.clone()]
            .into_iter()
            .flatten()
            .find(|program| {
                matches!(
                    program.as_str(),
                    "standard" | "daybreakBlue" | "daybreakRed"
                )
            })
    });

    let mut additional_context = input.t3_mcp.map_or_else(Map::new, |tools| {
        build_codex_additional_context(
            &CodexRuntimeInfo {
                model,
                model_name: None,
                reasoning_effort: effort.as_deref(),
            },
            tools,
        )
    });
    // Its own entry, so the folder list reaches the model without Ortres's MCP tools too.
    let workspace_instructions = build_workspace_instructions(RuntimePolicyFolders {
        cwd: policy.cwd.as_deref(),
        workspace: policy.workspace.as_ref(),
    });
    if !workspace_instructions.is_empty() {
        additional_context.insert(
            "t3_code_workspace".to_owned(),
            json!({ "kind": "application", "value": workspace_instructions }),
        );
    }
    // MCP-written app context must be quoted user input, not developer instructions.
    for entry in input.app_context {
        let kind = if entry.trusted == Some(true) {
            "application"
        } else {
            "untrusted"
        };
        additional_context.insert(
            entry.key.clone(),
            json!({ "kind": kind, "value": entry.text }),
        );
    }

    let mut params = Map::new();
    let mut set = |key: &str, value: Value| {
        params.insert(key.to_owned(), value);
    };
    set("threadId", json!(input.native_thread_id));
    set("input", json!(input.codex_input));
    if !additional_context.is_empty() {
        set("additionalContext", Value::Object(additional_context));
    }
    set("cwd", json!(policy.cwd));
    set("model", json!(model));
    // Catalogues can default summaries to "none", and turn/start overrides the user's config,
    // so pass theirs through or `auto`: some providers (Amazon Bedrock) reject `detailed`.
    set(
        "summary",
        input
            .configured_reasoning_summary
            .cloned()
            .unwrap_or_else(|| json!("auto")),
    );
    // Omitting the reviewer on resume preserves the previous Auto reviewer.
    set("approvalsReviewer", json!(defaults.approvals_reviewer));
    set("approvalPolicy", approval_policy);
    set("sandboxPolicy", sandbox_policy);
    let mut settings = json!({ "model": model });
    if let Some(effort) = effort {
        settings["reasoning_effort"] = json!(effort);
        set("effort", json!(effort));
    }
    if let Some(service_tier) = service_tier {
        set("serviceTier", json!(service_tier));
    }
    // Codex keeps no per-thread choice for this, so every turn must carry it.
    if let Some(program) = cyber_access_program {
        set("cyberAccessProgram", json!(program));
    }
    // Codex supplies its own mode instructions; send both modes to clear Plan on exit.
    set(
        "collaborationMode",
        json!({ "mode": policy.interaction_mode, "settings": settings }),
    );
    Ok(Value::Object(params))
}

/// `request_secret` can wait an hour; keep Codex's MCP timeout above that.
const CODEX_T3_MCP_TOOL_TIMEOUT_SEC: u64 = 65 * 60;
/// Holds T3 tools Codex must call directly, never from Code Mode. Calls arrive as
/// `t3-code-direct.<tool>`.
const CODEX_T3_DIRECT_MCP_SERVER: &str = "t3-code-direct";
/// The team tools go there too: Codex otherwise hides MCP tools behind tool search and Code Mode,
/// so a team's manager never saw team_send.
const CODEX_DIRECT_ONLY_T3_TOOLS: [&str; 15] = [
    "t3_thread_wait",
    "delegate_task",
    "team_send",
    "team_cancel",
    "team_task_return",
    "team_task_status",
    "team_queue_add",
    "team_queue_edit",
    "team_queue_remove",
    "team_queue_send",
    "team_queue_move",
    "team_rule_add",
    "team_rule_update",
    "team_rule_remove",
    "team_rule_read",
];
/// A library server launched with `npx -y` or `uvx` downloads its package on first use, which on
/// Windows takes longer than Codex's default 30 seconds.
const CODEX_LIBRARY_MCP_STARTUP_TIMEOUT_SEC: u64 = 120;

/// `codexStdioMcpServerNames`: the stdio servers of a `config/read` config, which Codex starts per
/// thread.
pub(super) fn codex_stdio_mcp_server_names(mcp_servers: &Value) -> Vec<String> {
    mcp_servers
        .as_object()
        .into_iter()
        .flatten()
        // Codex splits config override keys on every dot.
        .filter(|(name, server)| !name.contains('.') && server["command"].is_string())
        .map(|(name, _)| name.clone())
        .collect()
}

/// `codexLibraryMcpServers`: the user's MCP library servers as `mcp_servers.<name>` overrides.
pub fn codex_library_mcp_servers(selection: &LibraryMcpSelection) -> Map<String, Value> {
    let mut servers = Map::new();
    for server in &selection.servers {
        // Codex splits override keys on every dot, and these names belong to T3.
        if server.name.contains('.')
            || server.name == "t3-code"
            || server.name == CODEX_T3_DIRECT_MCP_SERVER
        {
            continue;
        }
        let mut entry = if server.transport == "stdio" {
            let Some(command) = &server.command else {
                continue;
            };
            let mut entry = json!({
                "command": command,
                "args": server.args,
                "startup_timeout_sec": CODEX_LIBRARY_MCP_STARTUP_TIMEOUT_SEC,
            });
            if let Some(env) = &server.env {
                entry["env"] = json!(env);
            }
            entry
        } else {
            let Some(url) = &server.url else {
                continue;
            };
            let mut entry = json!({ "url": url });
            if let Some(headers) = &server.headers {
                entry["http_headers"] = json!(headers);
            }
            entry
        };
        if let Some(disabled) = selection
            .disabled_tools
            .get(&server.name)
            .filter(|tools| !tools.is_empty())
        {
            entry["disabled_tools"] = json!(disabled);
        }
        servers.insert(format!("mcp_servers.{}", server.name), entry);
    }
    servers
}

/// The input of `codexThreadRuntimeParams`.
pub(super) struct CodexThreadRuntimeInput<'a> {
    pub thread_id: Option<&'a str>,
    pub mcp_session: Option<&'a McpProviderSessionConfig>,
    pub stdio_mcp_servers: &'a [String],
    pub library: &'a LibraryMcpSelection,
    pub model_selection: Option<&'a ModelSelection>,
    pub reasoning_effort: Option<&'a str>,
    pub runtime_policy: Option<&'a ProviderAdapterV2RuntimePolicy>,
}

/// `codexThreadRuntimeParams`, over `CODEX_THREAD_CONFIG`.
pub(super) fn codex_thread_runtime_params(
    input: &CodexThreadRuntimeInput<'_>,
) -> Map<String, Value> {
    let mut config = Map::new();
    let mut set = |key: String, value: Value| {
        config.insert(key, value);
    };
    set("tools.update_plan.enabled".to_owned(), json!(true));
    // The 1 s default excludes cold npx/uvx servers from the first model request.
    set("mcp_optional_startup_grace_ms".to_owned(), json!(10_000));
    // Tool calls stop waiting on the detailed reasoning summary.
    set(
        "features.concurrent_reasoning_summaries".to_owned(),
        json!(true),
    );
    // A loaded thread runs at its load effort; a higher turn/start effort is ignored.
    if let Some(effort) = input.reasoning_effort {
        set("model_reasoning_effort".to_owned(), json!(effort));
    }
    // One app-server serves many threads, so the id goes in per-thread shell config, not its env.
    if let Some(thread_id) = input.thread_id {
        set(
            format!("shell_environment_policy.set.{AGENT_THREAD_ENV}"),
            json!(thread_id),
        );
        // Codex starts the user's stdio MCP servers per thread, outside the shell policy.
        for name in input.stdio_mcp_servers {
            set(
                format!("mcp_servers.{name}.env.{AGENT_THREAD_ENV}"),
                json!(thread_id),
            );
        }
    }
    if let Some(session) = input.mcp_session {
        let server = json!({
            "url": session.endpoint,
            "tool_timeout_sec": CODEX_T3_MCP_TOOL_TIMEOUT_SEC,
            "http_headers": { "Authorization": session.authorization_header },
        });
        // Override only T3's servers so launch-argument MCP servers survive.
        let mut shared = server.clone();
        shared["disabled_tools"] = json!(CODEX_DIRECT_ONLY_T3_TOOLS);
        set("mcp_servers.t3-code".to_owned(), shared);
        // Code Mode runs a blocking wait or delegate wait as a nested call, and the model keeps
        // polling it. A second, direct-only registration makes it a plain tool call.
        let mut direct = server;
        direct["enabled_tools"] = json!(CODEX_DIRECT_ONLY_T3_TOOLS);
        direct["omit_tools_from"] = json!(["code_mode", "deferred"]);
        set(format!("mcp_servers.{CODEX_T3_DIRECT_MCP_SERVER}"), direct);
    }
    config.extend(codex_library_mcp_servers(input.library));

    let mut params = Map::new();
    if let Some(cwd) = input.runtime_policy.and_then(|policy| policy.cwd.as_ref()) {
        params.insert("cwd".to_owned(), json!(cwd));
    }
    if let Some(selection) = input.model_selection {
        params.insert("model".to_owned(), json!(selection.model));
    }
    params.insert("config".to_owned(), Value::Object(config));
    params
}

/// `providerSession`.
pub(super) fn provider_session(
    provider_session_id: &str,
    provider_instance_id: &str,
    capabilities: &Value,
    cwd: Option<&str>,
    model: &str,
    now: &str,
) -> Value {
    json!({
        "id": provider_session_id,
        "driver": CODEX_PROVIDER,
        "providerInstanceId": provider_instance_id,
        "status": "ready",
        "cwd": cwd.map_or_else(working_directory, str::to_owned),
        "model": model,
        "capabilities": capabilities,
        "createdAt": now,
        "updatedAt": now,
        "lastError": null,
    })
}

/// `codexNativeItemRef` for a thread or turn: `{ driver, nativeId, strength: "strong" }`.
pub(super) fn native_ref(native_id: &str) -> Value {
    json!({ "driver": CODEX_PROVIDER, "nativeId": native_id, "strength": "strong" })
}

/// `providerThreadFromCodexThread` for a thread of its own. `None` when `thread` has no id.
pub(super) fn provider_thread_from_codex_thread(
    app_thread_id: &str,
    provider_session_id: &str,
    provider_instance_id: &str,
    thread: &Value,
) -> Option<Value> {
    let native_thread_id = thread["id"].as_str()?;
    Some(json!({
        "id": derive::provider_thread(CODEX_PROVIDER, None, native_thread_id),
        "driver": CODEX_PROVIDER,
        "providerInstanceId": provider_instance_id,
        "providerSessionId": provider_session_id,
        "appThreadId": app_thread_id,
        "ownerNodeId": null,
        "nativeThreadRef": native_ref(native_thread_id),
        "nativeConversationHeadRef": null,
        "status": "idle",
        "firstRunOrdinal": null,
        "lastRunOrdinal": null,
        "handoffIds": [],
        "forkedFrom": null,
        "createdAt": codex_timestamp(&thread["createdAt"]),
        "updatedAt": codex_timestamp(&thread["updatedAt"]),
    }))
}

pub const CODEX_PROMPT_SUGGESTION_PROMPT: &str = "Predict the next message the user will send in this conversation. Reply with only that message, written as the user would type it, in under 20 words. Do not use tools. If there is no clear next step, reply with nothing.";

/// `providerThread.nativeThreadRef?.nativeId`.
pub(super) fn native_thread_id_of(provider_thread: &Value) -> Option<&str> {
    provider_thread["nativeThreadRef"]["nativeId"].as_str()
}

static ARCHIVED: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)\bsession \S+ is archived\b|\bcodex unarchive\b").ok());
static CLOSING: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?i)\bthread \S+ is closing\b").ok());

/// Codex refuses to resume a session archived elsewhere until it is unarchived.
pub(super) fn is_archived_message(message: &str) -> bool {
    ARCHIVED
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(message))
}

/// Codex refuses to resume a thread it is still unloading until it emits `thread/closed`.
pub(super) fn is_closing_message(message: &str) -> bool {
    CLOSING
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(message))
}
