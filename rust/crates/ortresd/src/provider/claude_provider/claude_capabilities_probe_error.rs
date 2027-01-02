//! Port of `apps/server/src/provider/ClaudeProvider.ts` lines 620–958: the workspace snapshot
//! and the provider status check.

use std::fmt;
use std::future::Future;
use std::io;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use futures::future::BoxFuture;
use ortres_provider::claude_catalog_effort::cap_claude_catalog_effort;
use ortres_provider::claude_launch::ClaudeLaunch;
use ortres_provider::claude_model_catalog::{
    ClaudeModelCatalog, ServerProviderModel, claude_reported_models,
    format_claude_version_upgrade_message, resolve_claude_models_for_version,
    resolve_claude_update_required_models,
};
use ortres_provider::claude_session::ClaudeTransport;
use ortres_provider::provider_core::server_snapshot_probe::{
    BuildServerProviderInput, ProbeCommands, ProviderProbeResult, ServerProviderPresentation,
    build_server_provider, compact_slash_command,
};
use ortres_provider::server_status::resolve_provider_probe_timeout_ms;
use ortres_provider::server_status::{
    CommandResult, is_command_missing_error, parse_cli_version_result, provider_probe_environment,
};
use serde_json::{Map, Value, json};

use super::non_empty_probe_string::{
    ClaudeCapabilitiesProbe, ClaudeCapabilitiesProbeSdkError, ClaudeProbeHost,
    ClaudeProviderSettings, dedupe_slash_commands, environment_map, probe_claude_capabilities,
};
use super::{
    CAPABILITIES_PROBE_TIMEOUT_MS, CLAUDE_PRESENTATION, CLAUDE_VERSION_CHECK_TIMEOUT_MS,
    ClaudeAuthStatusInput, ClaudeProbeSpawnVia, api_provider_auth_metadata, claude_auth_metadata,
    claude_auth_status, claude_provider_models,
};
use crate::provider::claude_usage_limits::{
    ClaudeScopedLimitNames, ClaudeUsageResponseInput, ServerProviderUnavailable,
    ServerProviderUsageLimits, claude_usage_response_to_limits, record_claude_usage_response,
};
use crate::provider::drivers::claude_home::{
    claude_signed_out_message, make_claude_environment, read_claude_settings_env,
};
use crate::provider::drivers::claude_skills::resolve_claude_config_dir_path::{
    ClaudeSkillsConfig, ServerProviderSkill, SkillHost, custom_claude_api_endpoint_host,
    discover_claude_skills,
};

/// `ClaudeCapabilitiesProbeError`: what a capabilities probe fails with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaudeCapabilitiesProbeError {
    Timeout,
    Sdk(ClaudeCapabilitiesProbeSdkError),
}

impl ClaudeCapabilitiesProbeError {
    /// The Effect error's `_tag`.
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Timeout => "TimeoutError",
            Self::Sdk(_) => "ClaudeCapabilitiesProbeSdkError",
        }
    }
}

impl fmt::Display for ClaudeCapabilitiesProbeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => formatter.write_str("Claude capability probe timed out."),
            Self::Sdk(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ClaudeCapabilitiesProbeError {}

/// `runClaudeCommand`, bounded by `timeout_ms`; `None` when it does not end in time.
/// `commands.spawn_and_collect` resolves the spawn command, as for every driver's probe.
async fn run_claude_command(
    commands: &ProbeCommands,
    settings: &ClaudeProviderSettings,
    args: &[&str],
    environment: &[(String, String)],
    cwd: Option<&str>,
    timeout_ms: u64,
) -> Option<Result<CommandResult, String>> {
    let claude_environment = make_claude_environment(&settings.home, environment);
    commands
        .run(
            &settings.home.binary_path,
            args,
            &environment_map(&claude_environment),
            cwd.filter(|cwd| !cwd.is_empty()),
            timeout_ms,
        )
        .await
}

async fn discover_skills(
    host: &ClaudeProbeHost,
    settings: &ClaudeProviderSettings,
    cwd: Option<&str>,
    environment: &[(String, String)],
) -> Vec<ServerProviderSkill> {
    let skill_host = SkillHost {
        home: host.home.clone(),
        platform: host.platform.clone(),
    };
    let home_path = settings.home.home_path.clone();
    let launch_args = settings.launch_args.clone();
    let environment = environment_map(environment);
    let cwd = cwd.map(str::to_owned);
    tokio::task::spawn_blocking(move || {
        discover_claude_skills(
            &ClaudeSkillsConfig {
                home_path: &home_path,
                launch_args: launch_args.as_deref(),
            },
            cwd.as_deref(),
            &environment,
            &skill_host,
        )
    })
    .await
    .unwrap_or_else(|error| {
        tracing::warn!(%error, "Claude skill discovery stopped.");
        Vec::new()
    })
}

fn slash_commands_with_compact(capabilities: Option<&ClaudeCapabilitiesProbe>) -> Vec<Value> {
    let mut commands = vec![compact_slash_command()];
    if let Some(capabilities) = capabilities {
        commands.extend(capabilities.slash_commands.iter().cloned());
    }
    dedupe_slash_commands(commands)
}

/// `probeClaudeWorkspaceSnapshot`: the machine snapshot with the workspace's skills and
/// commands.
#[allow(clippy::too_many_arguments)]
pub async fn probe_claude_workspace_snapshot<T, C, F>(
    host: &ClaudeProbeHost,
    settings: &ClaudeProviderSettings,
    machine_snapshot: &Map<String, Value>,
    cwd: &str,
    environment: &[(String, String)],
    auto_disabled: bool,
    connect: C,
) -> Map<String, Value>
where
    T: ClaudeTransport + 'static,
    C: FnOnce(ClaudeLaunch, Option<ClaudeProbeSpawnVia>) -> F,
    F: Future<Output = io::Result<T>>,
{
    let mut snapshot = machine_snapshot.clone();
    if auto_disabled {
        snapshot.insert(
            "supportedRuntimeModes".to_owned(),
            json!(CLAUDE_RUNTIME_MODES_WITHOUT_AUTO),
        );
    }
    if !settings.enabled {
        return snapshot;
    }
    let skills = discover_skills(host, settings, Some(cwd), environment).await;
    // A deleted worktree can never answer the probe. Pending would make clients rescan it
    // forever.
    let path = cwd.to_owned();
    let cwd_exists =
        tokio::task::spawn_blocking(move || Path::new(&path).try_exists().unwrap_or(true))
            .await
            .unwrap_or(true);
    let capabilities = if cwd_exists {
        probe_claude_capabilities(host, settings, environment, Some(cwd), false, connect)
            .await
            .ok()
    } else {
        None
    };
    snapshot.insert("skills".to_owned(), json!(skills));
    snapshot.insert(
        "slashCommands".to_owned(),
        Value::Array(slash_commands_with_compact(capabilities.as_ref())),
    );
    snapshot.insert(
        "slashCommandsPending".to_owned(),
        Value::Bool(cwd_exists && capabilities.is_none()),
    );
    snapshot
}

/// Claude's runtime modes without Auto, for when Claude's settings disable Auto mode.
const CLAUDE_RUNTIME_MODES_WITHOUT_AUTO: [&str; 3] =
    ["approval-required", "auto-accept-edits", "full-access"];

fn presentation(auto_disabled: bool) -> ServerProviderPresentation {
    ServerProviderPresentation {
        display_name: CLAUDE_PRESENTATION.display_name,
        show_interaction_mode_toggle: Some(CLAUDE_PRESENTATION.show_interaction_mode_toggle),
        reports_context_window: Some(CLAUDE_PRESENTATION.reports_context_window),
        supported_runtime_modes: auto_disabled.then(|| CLAUDE_RUNTIME_MODES_WITHOUT_AUTO.to_vec()),
        ..ServerProviderPresentation::default()
    }
}

fn model_values(models: &[ServerProviderModel]) -> Vec<Value> {
    models.iter().map(|model| json!(model)).collect()
}

fn catalog_models(catalog: &ClaudeModelCatalog) -> Vec<ServerProviderModel> {
    catalog
        .models
        .iter()
        .map(|entry| entry.model.clone())
        .collect()
}

/// A snapshot that stops before the account is known.
fn unknown_auth_probe(
    installed: bool,
    version: Option<String>,
    status: &'static str,
    message: impl Into<String>,
) -> ProviderProbeResult {
    ProviderProbeResult {
        installed,
        version,
        status,
        auth: json!({ "status": "unknown" }),
        message: Some(message.into()),
        usage_limits: None,
    }
}

fn snapshot(
    enabled: bool,
    checked_at: &str,
    models: &[ServerProviderModel],
    slash_commands: Vec<Value>,
    probe: ProviderProbeResult,
    auto_disabled: bool,
) -> Map<String, Value> {
    build_server_provider(BuildServerProviderInput {
        driver: None,
        presentation: presentation(auto_disabled),
        enabled,
        checked_at,
        models: model_values(models),
        slash_commands,
        probe,
    })
}

fn usage_limits_json(limits: &ServerProviderUsageLimits) -> Value {
    let windows: Vec<Value> = limits
        .windows
        .iter()
        .map(|window| {
            let mut value = Map::new();
            value.insert("id".to_owned(), json!(window.id));
            value.insert("kind".to_owned(), json!(window.kind));
            value.insert("label".to_owned(), json!(window.label));
            value.insert("usedPercent".to_owned(), json!(window.used_percent));
            if let Some(minutes) = window.window_duration_mins {
                value.insert("windowDurationMins".to_owned(), json!(minutes));
            }
            if let Some(resets_at) = &window.resets_at {
                value.insert("resetsAt".to_owned(), json!(resets_at));
            }
            if let Some(model_ids) = &window.model_ids {
                value.insert("modelIds".to_owned(), json!(model_ids));
            }
            if let Some(provider_ids) = &window.provider_ids {
                value.insert("providerIds".to_owned(), json!(provider_ids));
            }
            Value::Object(value)
        })
        .collect();
    let mut value = Map::new();
    value.insert("checkedAt".to_owned(), json!(limits.checked_at));
    value.insert("windows".to_owned(), Value::Array(windows));
    if let Some(zero_spend_cap) = limits.zero_spend_cap {
        value.insert("zeroSpendCap".to_owned(), json!(zero_spend_cap));
    }
    if let Some(credits) = &limits.reset_credits {
        let mut block = Map::new();
        block.insert("availableCount".to_owned(), json!(credits.available_count));
        if let Some(expires_at) = &credits.next_expires_at {
            block.insert("nextExpiresAt".to_owned(), json!(expires_at));
        }
        value.insert("resetCredits".to_owned(), Value::Object(block));
    }
    if let Some(external) = &limits.external_usage {
        value.insert(
            "externalUsage".to_owned(),
            json!({ "label": external.label, "url": external.url }),
        );
    }
    if let Some(unavailable) = &limits.unavailable {
        let mut block = Map::new();
        block.insert("reason".to_owned(), json!(unavailable.reason));
        if let Some(message) = &unavailable.message {
            block.insert("message".to_owned(), json!(message));
        }
        value.insert("unavailable".to_owned(), Value::Object(block));
    }
    Value::Object(value)
}

/// `path.resolve(cwd ?? ".")`.
fn resolve_cwd(cwd: Option<&str>) -> String {
    let cwd = cwd.filter(|cwd| !cwd.is_empty()).unwrap_or(".");
    let absolute = std::path::absolute(cwd).map_or_else(
        |_| cwd.to_owned(),
        |path| path.to_string_lossy().into_owned(),
    );
    if cfg!(windows) {
        ortres_paths::normalize_win32_path(&absolute)
    } else {
        ortres_paths::normalize_posix_path(&absolute)
    }
}

/// `resolveCapabilities`, run only once the CLI's version probe succeeded.
pub type ClaudeCapabilitiesResolution<'a> =
    BoxFuture<'a, Result<Option<ClaudeCapabilitiesProbe>, ClaudeCapabilitiesProbeError>>;

/// `resolveResetCredits`: the `resetCredits` value for a CLI version.
pub type ClaudeResetCreditsResolver<'a> =
    Box<dyn FnOnce(String) -> BoxFuture<'a, Option<Value>> + Send + 'a>;

/// The input of `checkClaudeProviderStatus`.
pub struct ClaudeStatusCheck<'a> {
    pub settings: &'a ClaudeProviderSettings,
    pub resolve_capabilities: Option<ClaudeCapabilitiesResolution<'a>>,
    pub environment: &'a [(String, String)],
    pub cwd: Option<&'a str>,
    pub model_catalog: &'a ClaudeModelCatalog,
    /// Shared with the adapter so turn events reuse the scoped-bucket names this probe saw.
    pub scoped_limit_names: Option<&'a Mutex<ClaudeScopedLimitNames>>,
    pub resolve_reset_credits: Option<ClaudeResetCreditsResolver<'a>>,
    /// Whether Claude's settings turn Auto mode off.
    pub auto_disabled: bool,
}

/// `checkClaudeProviderStatus`: a `ServerProviderDraft`.
pub async fn check_claude_provider_status(
    host: &ClaudeProbeHost,
    commands: &ProbeCommands,
    check: ClaudeStatusCheck<'_>,
) -> Map<String, Value> {
    let ClaudeStatusCheck {
        settings,
        resolve_capabilities,
        environment,
        cwd,
        model_catalog,
        scoped_limit_names,
        resolve_reset_credits,
        auto_disabled,
    } = check;
    let checked_at = (host.now_iso)();
    let all_models =
        claude_provider_models(&catalog_models(model_catalog), &settings.custom_models);
    let failed = |probe: ProviderProbeResult| {
        snapshot(
            settings.enabled,
            &checked_at,
            &all_models,
            Vec::new(),
            probe,
            auto_disabled,
        )
    };

    if !settings.enabled {
        return failed(unknown_auth_probe(
            false,
            None,
            "warning",
            "Claude is disabled in Ortres settings.",
        ));
    }

    let environment_values = environment_map(environment);
    let probe_environment: Vec<(String, String)> = provider_probe_environment(&environment_values)
        .into_iter()
        .collect();
    let version_probe = run_claude_command(
        commands,
        settings,
        &["--version"],
        &probe_environment,
        cwd,
        resolve_provider_probe_timeout_ms(
            "claude",
            CLAUDE_VERSION_CHECK_TIMEOUT_MS,
            &environment_values,
        ),
    )
    .await;

    let version = match version_probe {
        Some(Err(error)) => {
            let missing = is_command_missing_error(&error);
            tracing::warn!(missing, "Claude Agent CLI health check failed.");
            return failed(unknown_auth_probe(
                !missing,
                None,
                "error",
                if missing {
                    "Claude Agent CLI (`claude`) was not found on PATH."
                } else {
                    "Failed to execute Claude Agent CLI health check."
                },
            ));
        }
        None => {
            return failed(unknown_auth_probe(
                true,
                None,
                "error",
                "Claude Agent CLI is installed but failed to run. Timed out while running command.",
            ));
        }
        Some(Ok(version)) => version,
    };
    let parsed_version = parse_cli_version_result(&version);
    if version.code != 0 {
        tracing::warn!(
            exitCode = version.code,
            stdoutLength = version.stdout.len(),
            stderrLength = version.stderr.len(),
            "Claude Agent CLI version probe exited with a non-zero status."
        );
        return failed(unknown_auth_probe(
            true,
            parsed_version,
            "error",
            "Claude Agent CLI is installed but failed to run.",
        ));
    }

    let update_required_models =
        resolve_claude_update_required_models(model_catalog, parsed_version.as_deref());
    let upgrade_message =
        format_claude_version_upgrade_message(model_catalog, parsed_version.as_deref(), None);

    let probe_result = match resolve_capabilities {
        Some(resolution) => resolution.await,
        None => Ok(None),
    };
    let (capabilities, probe_failure) = match probe_result {
        Ok(capabilities) => (capabilities, None),
        Err(error) => (None, Some(error)),
    };
    let mut models = resolve_claude_models_for_version(model_catalog, parsed_version.as_deref());
    models.extend(claude_reported_models(
        model_catalog,
        &settings.custom_models,
        capabilities
            .as_ref()
            .and_then(|capabilities| capabilities.models.as_deref()),
    ));
    let models = cap_claude_catalog_effort(
        model_catalog,
        &claude_provider_models(&models, &settings.custom_models),
        capabilities
            .as_ref()
            .and_then(|capabilities| capabilities.effort_cap_sources.as_deref())
            .unwrap_or_default(),
    );
    let skills = discover_skills(host, settings, cwd, environment).await;
    let slash_commands = slash_commands_with_compact(capabilities.as_ref());
    let listed = |probe: ProviderProbeResult| {
        let mut draft = snapshot(
            settings.enabled,
            &checked_at,
            &models,
            slash_commands.clone(),
            probe,
            auto_disabled,
        );
        if !update_required_models.is_empty() {
            draft.insert(
                "updateRequiredModels".to_owned(),
                json!(update_required_models),
            );
        }
        draft.insert("skills".to_owned(), json!(skills));
        draft
    };

    let Some(capabilities) = capabilities else {
        let message = match probe_failure {
            Some(ClaudeCapabilitiesProbeError::Timeout) => format!(
                "Timed out after {}s while checking Claude account status.",
                resolve_provider_probe_timeout_ms(
                    "claude",
                    CAPABILITIES_PROBE_TIMEOUT_MS,
                    &environment_values,
                ) as f64
                    / 1_000.0
            ),
            Some(_) => "Claude Agent CLI failed while checking account status.".to_owned(),
            None => "Could not verify Claude authentication status from initialization result."
                .to_owned(),
        };
        return listed(unknown_auth_probe(true, parsed_version, "warning", message));
    };

    // First-party account fields cannot verify custom endpoint credentials.
    let base_url = read_claude_settings_env(&settings.home, cwd, environment)
        .anthropic_base_url
        .or_else(|| environment_values.get("ANTHROPIC_BASE_URL").cloned());
    let custom_api_endpoint = custom_claude_api_endpoint_host(base_url.as_deref()).is_some();
    let endpoint = base_url
        .as_deref()
        .filter(|_| custom_api_endpoint)
        .and_then(|url| reqwest::Url::parse(ortres_shared::js_text::js_trim(url)).ok())
        .map(|url| url.origin().ascii_serialization());
    let authentication = claude_auth_status(ClaudeAuthStatusInput {
        email: capabilities.email.as_deref(),
        subscription_type: capabilities.subscription_type.as_deref(),
        token_source: capabilities.token_source.as_deref(),
        api_key_source: capabilities.api_key_source.as_deref(),
        api_provider: capabilities.api_provider.as_deref(),
    });
    if !custom_api_endpoint && authentication == "unauthenticated" {
        let claude_environment = make_claude_environment(&settings.home, environment);
        let config_dir = claude_environment
            .iter()
            .find(|(name, _)| name == "CLAUDE_CONFIG_DIR")
            .map(|(_, value)| value.as_str());
        let message = match config_dir {
            None => "Claude Code is not authenticated. Run `claude auth login` and try again."
                .to_owned(),
            Some(config_dir) => claude_signed_out_message(Some(config_dir), &resolve_cwd(cwd)),
        };
        return listed(ProviderProbeResult {
            installed: true,
            version: parsed_version,
            status: "error",
            auth: json!({ "status": "unauthenticated" }),
            message: Some(message),
            usage_limits: None,
        });
    }

    let mut auth = Map::new();
    auth.insert("status".to_owned(), json!("authenticated"));
    let present = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
    if let Some(email) = present(&capabilities.email) {
        auth.insert("email".to_owned(), json!(email));
    }
    if let Some(workspace_id) = present(&capabilities.workspace_id) {
        auth.insert("workspaceId".to_owned(), json!(workspace_id));
    }
    // A proxy's ANTHROPIC_AUTH_TOKEN reads as an API key; the endpoint is what the token is for.
    let metadata = api_provider_auth_metadata(capabilities.api_provider.as_deref());
    match metadata {
        Some(metadata) => {
            auth.insert("type".to_owned(), json!(metadata.auth_type));
            auth.insert("label".to_owned(), json!(metadata.label));
        }
        None if custom_api_endpoint => {
            auth.insert("type".to_owned(), json!("customEndpoint"));
            auth.insert("label".to_owned(), json!("Custom API endpoint"));
            if let Some(endpoint) = endpoint {
                auth.insert("endpoint".to_owned(), json!(endpoint));
            }
        }
        None => {
            if let Some(metadata) = claude_auth_metadata(
                capabilities.subscription_type.as_deref(),
                capabilities.token_source.as_deref(),
                capabilities.api_key_source.as_deref(),
            ) {
                auth.insert("type".to_owned(), json!(metadata.auth_type));
                auth.insert("label".to_owned(), json!(metadata.label));
            }
        }
    }

    let usage_checked_at = capabilities
        .usage_checked_at
        .clone()
        .unwrap_or_else(|| checked_at.clone());
    let usage_limits = match capabilities.usage.clone() {
        None => ServerProviderUsageLimits {
            checked_at: checked_at.clone(),
            windows: Vec::new(),
            zero_spend_cap: None,
            reset_credits: None,
            external_usage: None,
            unavailable: Some(ServerProviderUnavailable {
                reason: "probeFailed".to_owned(),
                message: None,
            }),
        },
        Some(response) => {
            let input = ClaudeUsageResponseInput {
                checked_at: usage_checked_at,
                response,
            };
            match scoped_limit_names {
                Some(names) => record_claude_usage_response(
                    &mut names.lock().unwrap_or_else(PoisonError::into_inner),
                    input,
                ),
                None => claude_usage_response_to_limits(input).0,
            }
        }
    };
    let available = usage_limits.unavailable.is_none();
    let mut usage_limits = usage_limits_json(&usage_limits);
    let subscribed = present(&capabilities.subscription_type).is_some();
    if let Some(resolve) = resolve_reset_credits
        && subscribed
        && available
        && let Some(version) = parsed_version.clone().filter(|version| !version.is_empty())
        && let Some(credits) = resolve(version).await
        && let Some(limits) = usage_limits.as_object_mut()
    {
        limits.insert("resetCredits".to_owned(), credits);
    }

    listed(ProviderProbeResult {
        installed: true,
        version: parsed_version,
        status: "ready",
        auth: Value::Object(auth),
        message: upgrade_message,
        usage_limits: Some(usage_limits),
    })
}

/// `makePendingClaudeProvider`; `checked_at` is now.
pub fn make_pending_claude_provider(
    settings: &ClaudeProviderSettings,
    model_catalog: &ClaudeModelCatalog,
    checked_at: &str,
) -> Map<String, Value> {
    let models = claude_provider_models(&catalog_models(model_catalog), &settings.custom_models);
    let message = if settings.enabled {
        "Claude provider status has not been checked in this session yet."
    } else {
        "Claude is disabled in Ortres settings."
    };
    snapshot(
        settings.enabled,
        checked_at,
        &models,
        Vec::new(),
        unknown_auth_probe(false, None, "warning", message),
        false,
    )
}
