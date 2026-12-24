#![allow(dead_code)]

//! Port of `packages/provider-kiro/src/server/status.ts`. The parsers of the CLI's outputs are in
//! `kiro_cli`.

use std::collections::HashMap;
use std::sync::Mutex;

use futures::future::join;
use serde_json::{Map, Value, json};

use super::server_acp_support::{KIRO_SUPPORTED_RUNTIME_MODES, make_kiro_acp_runtime};
use super::server_adapter::kiro_adapter::KIRO_PROVIDER;
use super::settings::KiroSettings;
use crate::kiro_cli::{
    CliOutput, kiro_agent_descriptor, kiro_auth_from_whoami, kiro_built_in_models,
    kiro_models_from_list,
};
use crate::provider_acp::server_adapter::AcpClientInfo;
use crate::provider_acp::server_adapter::acp_runtime::AcpRuntimeRef;
use crate::provider_acp::server_adapter::acp_session_runtime_options::{
    AcpSessionRuntimeLayer, AcpSessionRuntimeOptions,
};
use crate::provider_acp::server_adapter::acp_session_scope::lock;
use crate::provider_core::server_snapshot_probe::{
    AUTH_PROBE_TIMEOUT_MS, BuildServerProviderInput, ProbeCommands, ProviderProbeResult,
    ServerProviderPresentation, build_server_provider, compact_slash_command,
    provider_models_from_settings, timeout_option,
};
use crate::server_acp_session_router::AcpError;
use crate::server_status::{
    CommandResult, is_command_missing_error, parse_cli_version_result, provider_probe_environment,
    resolve_provider_probe_timeout_ms,
};

const KIRO_API_KEY_ENV: &str = "KIRO_API_KEY";
const VERSION_PROBE_TIMEOUT_MS: u64 = 10_000;

/// The agent picker is not a model trait, but the composer reads options per model, so every
/// model, custom ones included, carries it.
fn kiro_models(
    settings: &KiroSettings,
    listed: Option<Vec<Value>>,
    agents: Option<&Value>,
) -> Vec<Value> {
    let mut models = provider_models_from_settings(
        listed.unwrap_or_else(kiro_built_in_models),
        &settings.custom_models,
        &json!({ "optionDescriptors": [] }),
    );
    if let Some(agents) = agents {
        for model in &mut models {
            let mut descriptors = model["capabilities"]["optionDescriptors"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if descriptors
                .iter()
                .all(|descriptor| descriptor["id"] != agents["id"])
            {
                descriptors.push(agents.clone());
                model["capabilities"] = json!({ "optionDescriptors": descriptors });
            }
        }
    }
    models
}

fn snapshot(
    settings: &KiroSettings,
    checked_at: &str,
    probe: ProviderProbeResult,
    listed: Option<Vec<Value>>,
    agents: Option<&Value>,
) -> Map<String, Value> {
    build_server_provider(BuildServerProviderInput {
        // Gives the snapshot its version advisory; Kiro runs no enrichment pass.
        driver: Some(KIRO_PROVIDER),
        presentation: ServerProviderPresentation {
            display_name: "Kiro",
            show_interaction_mode_toggle: Some(false),
            supported_runtime_modes: Some(KIRO_SUPPORTED_RUNTIME_MODES.to_vec()),
            ..ServerProviderPresentation::default()
        },
        enabled: settings.enabled,
        checked_at,
        models: kiro_models(settings, listed, agents),
        // `/compact` runs `_kiro/session/compact`; see `kiro_compact_session`.
        slash_commands: vec![compact_slash_command()],
        probe,
    })
}

fn probe_result(
    installed: bool,
    version: Option<String>,
    status: &'static str,
    auth: Value,
    message: Option<&str>,
) -> ProviderProbeResult {
    ProviderProbeResult {
        installed,
        version,
        status,
        auth,
        message: message.map(str::to_owned),
        usage_limits: None,
    }
}

/// `buildInitialKiroProviderSnapshot`; `checked_at` is `DateTime.now`.
pub fn build_initial_kiro_provider_snapshot(
    settings: &KiroSettings,
    checked_at: &str,
) -> Map<String, Value> {
    let message = if settings.enabled {
        "Checking Kiro CLI availability..."
    } else {
        "Kiro is disabled in Ortres settings."
    };
    let probe = probe_result(
        settings.enabled,
        None,
        "warning",
        json!({ "status": "unknown" }),
        Some(message),
    );
    snapshot(settings, checked_at, probe, None, None)
}

/// What `checkKiroProviderStatus` reads from its services.
#[derive(Clone)]
pub struct KiroProbeServices {
    pub commands: ProbeCommands,
    pub session_runtime: AcpSessionRuntimeLayer,
    /// `HostProcess.WorkingDirectory`, which the agent probe runs in.
    pub working_directory: String,
}

struct KiroProbe<'a> {
    services: &'a KiroProbeServices,
    settings: &'a KiroSettings,
    environment: &'a HashMap<String, String>,
    probe_environment: HashMap<String, String>,
}

impl KiroProbe<'_> {
    fn timeout_ms(&self, timeout_ms: u64) -> u64 {
        resolve_provider_probe_timeout_ms(KIRO_PROVIDER, timeout_ms, self.environment)
    }

    /// `runKiroCli`; `None` when it does not end within `timeout_ms`.
    async fn run_kiro_cli(
        &self,
        args: &[&str],
        timeout_ms: u64,
    ) -> Option<Result<CommandResult, String>> {
        let command = if self.settings.binary_path.is_empty() {
            "kiro-cli"
        } else {
            &self.settings.binary_path
        };
        let timeout_ms = self.timeout_ms(timeout_ms);
        self.services
            .commands
            .run(command, args, &self.probe_environment, None, timeout_ms)
            .await
    }

    /// Asks Kiro for its agents with `initialize` and `_kiro/config/template` and nothing more: no
    /// `session/new`, so no MCP server starts and no session is stored.
    async fn probe_kiro_agents(&self) -> Option<Value> {
        let opened: Mutex<Option<AcpRuntimeRef>> = Mutex::new(None);
        let ask = async {
            let runtime = make_kiro_acp_runtime(
                &self.services.session_runtime,
                self.settings,
                self.probe_environment.clone(),
                &self.services.working_directory,
                |spawn| {
                    AcpSessionRuntimeOptions::new(
                        spawn,
                        AcpClientInfo {
                            name: "t3-code-provider-probe".to_owned(),
                            title: None,
                            version: "0.0.0".to_owned(),
                        },
                    )
                },
            )
            .await?;
            *lock(&opened) = Some(runtime.clone());
            runtime.initialize().await?;
            runtime.request("_kiro/config/template", json!({})).await
        };
        let template: Option<Result<Value, AcpError>> = timeout_option(
            &self.services.commands.sleep,
            self.timeout_ms(AUTH_PROBE_TIMEOUT_MS),
            ask,
        )
        .await;
        let runtime = lock(&opened).take();
        if let Some(runtime) = runtime {
            runtime.dispose().await;
        }
        kiro_agent_descriptor(&template?.ok()?)
    }
}

fn with_cli_output<T>(
    result: Option<&CommandResult>,
    read: impl FnOnce(Option<&CliOutput>) -> T,
) -> T {
    let output = result.map(|result| CliOutput {
        // `kiro_cli` only tells a zero exit from any other.
        code: i32::try_from(result.code).unwrap_or(-1),
        stdout: &result.stdout,
    });
    read(output.as_ref())
}

/// `checkKiroProviderStatus`; `checked_at` is `DateTime.now`.
pub async fn check_kiro_provider_status(
    services: &KiroProbeServices,
    settings: &KiroSettings,
    environment: &HashMap<String, String>,
    checked_at: &str,
) -> Map<String, Value> {
    let unknown = || json!({ "status": "unknown" });
    let unavailable = |probe| snapshot(settings, checked_at, probe, None, None);
    if !settings.enabled {
        return unavailable(probe_result(
            false,
            None,
            "warning",
            unknown(),
            Some("Kiro is disabled in Ortres settings."),
        ));
    }

    let probe = KiroProbe {
        services,
        settings,
        environment,
        probe_environment: provider_probe_environment(environment),
    };
    let version_output = match probe
        .run_kiro_cli(&["--version"], VERSION_PROBE_TIMEOUT_MS)
        .await
    {
        Some(Ok(output)) => output,
        failed => {
            let missing = matches!(&failed, Some(Err(error)) if is_command_missing_error(error));
            let message = if missing {
                "Kiro CLI (`kiro-cli`) is not installed or not on PATH."
            } else {
                "Failed to run `kiro-cli --version`."
            };
            return unavailable(probe_result(
                !missing,
                None,
                "error",
                unknown(),
                Some(message),
            ));
        }
    };
    let version = parse_cli_version_result(&version_output);
    if version_output.code != 0 {
        return unavailable(probe_result(
            true,
            version,
            "error",
            unknown(),
            Some("Kiro CLI is installed but failed to run."),
        ));
    }

    let whoami = probe
        .run_kiro_cli(&["whoami", "--format", "json"], AUTH_PROBE_TIMEOUT_MS)
        .await
        .and_then(Result::ok);
    let auth = with_cli_output(whoami.as_ref(), |output| {
        let api_key = environment.get(KIRO_API_KEY_ENV).map(String::as_str);
        kiro_auth_from_whoami(output, api_key)
    });
    if auth["status"] == "unauthenticated" {
        return unavailable(probe_result(
            true,
            version,
            "error",
            auth,
            Some("Kiro CLI is installed but not signed in. Run `kiro-cli login`."),
        ));
    }
    // Signed out, `--list-models` starts a browser login instead, and the agent probe fails to
    // start, so both run only once `whoami` has confirmed the account. Without an agent list the
    // composer shows no agent picker.
    if auth["status"] != "authenticated" {
        return unavailable(probe_result(
            true,
            version,
            "warning",
            auth,
            Some("Could not confirm the Kiro sign-in. Run `kiro-cli whoami` to check."),
        ));
    }
    let (listed, agents) = join(
        probe.run_kiro_cli(
            &["chat", "--list-models", "--format", "json"],
            AUTH_PROBE_TIMEOUT_MS,
        ),
        probe.probe_kiro_agents(),
    )
    .await;
    let listed = with_cli_output(listed.and_then(Result::ok).as_ref(), kiro_models_from_list);
    snapshot(
        settings,
        checked_at,
        probe_result(true, version, "ready", auth, None),
        listed,
        agents.as_ref(),
    )
}

#[cfg(test)]
#[path = "status_tests.rs"]
mod status_tests;
