#![allow(dead_code)]

//! Text generation through `codex exec`, ported from
//! `apps/server/src/textGeneration/CodexTextGeneration.ts`.

use std::any::Any;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use ortres_provider::claude_model_catalog::ServerProviderModel;
use ortres_provider::codex_launch_args::{
    ORTRES_CODEX_LAUNCH_ARGS_ENV, codex_exec_launch_args, codex_mcp_list_launch_args,
    resolve_codex_launch_args,
};
use ortres_provider::codex_models::codex_model_family;
use ortres_provider::custom_models::read_custom_model_entries;
use ortres_provider::provider_core::server_text_generation_operations::{
    Operation, ProviderTextGeneration, Request, from_runner,
};
use ortres_provider::provider_core::server_text_generation_utils::TextGenerationError;
use ortres_provider::provider_options::get_model_selection_string_option_value;
use ortres_shared::host_process::home_directory;
use ortres_shared::js_text::{is_js_space, js_trim};
use ortres_shared::server_settings::DEFAULT_TEXT_GENERATION_REASONING_EFFORT;
use serde::Deserialize;
use serde_json::Value;

use super::claude_text_generation::{
    CliCommand, CliTextGenerationServices, decode_structured_output, host_environment,
    image_attachment_paths, read_stream_as_string, run_cli, spawn_cli, text_generation_error,
};
use crate::codex_model_options::get_codex_service_tier_option_value;
use crate::provider::codex_gateway::CodexGatewaySource;
use crate::provider::drivers::claude_home::HostEnvironment;

const CODEX_TIMEOUT_MS: u64 = 180_000;
const CODEX_MCP_LIST_TIMEOUT_MS: u64 = 10_000;
/// Plugins/apps add MCP servers; use trailing config overrides because --disable loses to user -c
/// flags. Codex also reads the legacy connectors key for apps.
const CODEX_NO_PLUGIN_ARGS: [&str; 6] = [
    "--config",
    "features.connectors=false",
    "--config",
    "features.plugins=false",
    "--config",
    "features.apps=false",
];
/// `CODEX_CLIENT_NAME`.
const CODEX_CLIENT_NAME: &str = "Ortres";

#[derive(Debug, Deserialize)]
struct CodexMcpServer {
    name: String,
    enabled: bool,
}

/// `codexMcpServersOff`: mcp_servers={} merges instead of replacing; disable named entries and
/// quote dotted names.
fn codex_mcp_servers_off(names: &[String]) -> Option<String> {
    if names.is_empty() {
        return None;
    }
    let servers = names
        .iter()
        .map(|name| format!("{}={{enabled=false}}", Value::from(name.as_str())))
        .collect::<Vec<_>>();
    Some(format!("mcp_servers={{{}}}", servers.join(",")))
}

/// `codexMcpServerOffFlags`: Codex splits -c keys at the first "=" and on every dot, so only those
/// names take a dotted flag.
fn codex_mcp_server_off_flags(names: &[String]) -> Vec<String> {
    names
        .iter()
        .filter(|name| !name.contains(['.', '=']))
        .flat_map(|name| {
            [
                "--config".to_string(),
                format!("mcp_servers.{name}.enabled=false"),
            ]
        })
        .collect()
}

/// `/\bmcp_servers\s*=/`.
fn sets_mcp_table(arg: &str) -> bool {
    const KEY: &str = "mcp_servers";
    arg.match_indices(KEY).any(|(index, _)| {
        let inside_word = arg[..index]
            .ends_with(|character: char| character.is_ascii_alphanumeric() || character == '_');
        !inside_word
            && arg[index + KEY.len()..]
                .trim_start_matches(is_js_space)
                .starts_with('=')
    })
}

/// The `CodexSettings` fields text generation reads.
#[derive(Debug, Clone, Default)]
pub struct CodexTextGenerationSettings {
    pub binary_path: String,
    pub home_path: String,
    pub launch_args: String,
    /// The raw `customModels` setting.
    pub custom_models: Value,
}

/// `CodexEffectiveRuntime`, as far as text generation reads it.
pub struct CodexEffectiveRuntime {
    pub config: CodexTextGenerationSettings,
    pub environment: HostEnvironment,
    /// What the runtime needs kept until the run ends; the scope's finalizers in TypeScript.
    pub lease: Option<Box<dyn Any + Send + Sync>>,
}

/// `getModels`.
pub type CodexModelsSource =
    Arc<dyn Fn() -> BoxFuture<'static, Vec<ServerProviderModel>> + Send + Sync>;
/// `resolveRuntime`; the error is the `ProviderSetupError`'s `detail`.
pub type ResolveCodexRuntime =
    Arc<dyn Fn() -> BoxFuture<'static, Result<CodexEffectiveRuntime, String>> + Send + Sync>;

struct CodexTextGeneration {
    config: CodexTextGenerationSettings,
    environment: HostEnvironment,
    get_models: Option<CodexModelsSource>,
    resolve_runtime: Option<ResolveCodexRuntime>,
    gateway: Option<CodexGatewaySource>,
    services: CliTextGenerationServices,
}

/// `makeCodexTextGeneration`. Without an `environment` it uses the server's own.
pub fn make_codex_text_generation(
    config: CodexTextGenerationSettings,
    environment: Option<HostEnvironment>,
    get_models: Option<CodexModelsSource>,
    resolve_runtime: Option<ResolveCodexRuntime>,
    gateway: Option<CodexGatewaySource>,
    services: CliTextGenerationServices,
) -> ProviderTextGeneration {
    let branch_names = Arc::clone(&services.branch_names);
    let generation = Arc::new(CodexTextGeneration {
        config,
        environment: environment.unwrap_or_else(host_environment),
        get_models,
        resolve_runtime,
        gateway,
        services,
    });
    from_runner(
        Arc::new(move |request| {
            let generation = Arc::clone(&generation);
            Box::pin(async move { generation.run_codex_json(request).await })
        }),
        branch_names,
    )
}

/// A file alone in its own temporary directory, both removed on drop.
struct TempFile {
    path: String,
    _directory: tempfile::TempDir,
}

fn write_temp_file(
    operation: Operation,
    prefix: &str,
    content: &str,
) -> Result<TempFile, TextGenerationError> {
    let write = || {
        let directory = tempfile::Builder::new()
            .prefix(&format!("ortres-{prefix}-{}-", std::process::id()))
            .tempdir()?;
        let path = directory.path().join("content");
        std::fs::write(&path, content)?;
        Ok(TempFile {
            path: path.to_string_lossy().into_owned(),
            _directory: directory,
        })
    };
    write().map_err(|cause: std::io::Error| {
        text_generation_error(
            operation,
            "Failed to write temp file",
            Some(cause.to_string()),
        )
    })
}

/// The model to run, and whether it is a fallback the selection's options may not fit.
fn choose_model(
    requested: &str,
    models: &[ServerProviderModel],
    custom_models: &Value,
) -> (String, bool) {
    let listed = || models.iter().filter(|model| !model.is_custom);
    let family = codex_model_family(requested);
    let matched = models
        .iter()
        .find(|model| model.slug == requested)
        .map(|model| model.slug.clone())
        // Managed snapshots omit configured custom models; send those as requested.
        .or_else(|| {
            read_custom_model_entries(custom_models)
                .into_iter()
                .find(|entry| entry.slug == requested)
                .map(|entry| entry.slug)
        })
        .or_else(|| {
            listed()
                .find(|model| codex_model_family(&model.slug) == family)
                .map(|model| model.slug.clone())
        });
    if let Some(matched) = matched {
        return (matched, false);
    }
    // An unlisted slug is one this account can't run, e.g. gpt-6-luna on a ChatGPT login.
    let model = listed()
        .find(|model| model.is_default == Some(true))
        .or_else(|| listed().find(|model| model.is_legacy != Some(true)))
        .or_else(|| listed().next())
        .map_or(requested, |model| model.slug.as_str());
    (model.to_string(), model != requested)
}

impl CodexTextGeneration {
    async fn materialize_image_attachments(&self, attachments: Option<&[Value]>) -> Vec<String> {
        let mut image_paths = Vec::new();
        for (_, path) in image_attachment_paths(&self.services.attachments_dir, attachments) {
            if Path::new(&path).is_absolute()
                && tokio::fs::metadata(&path)
                    .await
                    .is_ok_and(|info| info.is_file())
            {
                image_paths.push(path);
            }
        }
        image_paths
    }

    /// The names `codex mcp list` reports as enabled, or why they are unknown.
    async fn read_enabled_mcp_servers(
        &self,
        binary: &str,
        cwd: &str,
        env: &HashMap<String, String>,
        launch_args: Vec<String>,
    ) -> Result<Vec<String>, String> {
        let mut args = launch_args;
        args.extend(CODEX_NO_PLUGIN_ARGS.map(str::to_string));
        args.extend(["mcp", "list", "--json"].map(str::to_string));
        let child = spawn_cli(
            &self.services.spawner,
            CliCommand {
                binary: binary.to_string(),
                args,
                cwd: cwd.to_string(),
                lookup_env: env.clone(),
                env: env.clone(),
            },
        )
        .await
        .map_err(|_| "spawn".to_string())?;
        let (stdout, _, exit_code) = futures::future::try_join3(
            read_stream_as_string(child.stdout()),
            read_stream_as_string(child.stderr()),
            child.exit_code(),
        )
        .await
        .map_err(|_| "read".to_string())?;
        if exit_code != 0 {
            return Err(format!("exit {exit_code}"));
        }
        let servers: Vec<CodexMcpServer> =
            serde_json::from_str(&stdout).map_err(|_| "decode".to_string())?;
        Ok(servers
            .into_iter()
            .filter(|server| server.enabled)
            .map(|server| server.name)
            .collect())
    }

    async fn list_enabled_mcp_servers(
        &self,
        binary: &str,
        cwd: &str,
        env: &HashMap<String, String>,
        launch_args: Vec<String>,
    ) -> Vec<String> {
        let listed = tokio::time::timeout(
            Duration::from_millis(CODEX_MCP_LIST_TIMEOUT_MS),
            self.read_enabled_mcp_servers(binary, cwd, env, launch_args),
        )
        .await
        .unwrap_or_else(|_| Err("timeout".to_string()));
        listed.unwrap_or_else(|reason| {
            tracing::warn!(
                reason,
                "codex mcp list failed; text generation keeps its MCP servers"
            );
            Vec::new()
        })
    }

    async fn run_codex_command(
        &self,
        request: &Request,
        schema_path: &str,
        output_path: &str,
        image_paths: &[String],
    ) -> Result<(), TextGenerationError> {
        let operation = request.operation;
        let resolved = match &self.resolve_runtime {
            Some(resolve_runtime) => Some(
                resolve_runtime()
                    .await
                    .map_err(|detail| text_generation_error(operation, detail, None))?,
            ),
            None => None,
        };
        let (config, environment) = resolved
            .as_ref()
            .map_or((&self.config, &self.environment), |runtime| {
                (&runtime.config, &runtime.environment)
            });
        let models = match &self.get_models {
            Some(get_models) => get_models().await,
            None => Vec::new(),
        };
        let selection = &request.model_selection;
        let (model, fell_back) =
            choose_model(&selection.model, &models, &self.config.custom_models);
        let environment: HashMap<String, String> = environment.iter().cloned().collect();
        let launch_args = resolve_codex_launch_args(
            Some(&config.launch_args),
            environment
                .get(ORTRES_CODEX_LAUNCH_ARGS_ENV)
                .map(String::as_str),
        );
        // The selection's options were chosen for the requested model and may not fit a fallback.
        let reasoning_effort = (!fell_back)
            .then(|| get_model_selection_string_option_value(Some(selection), "reasoningEffort"))
            .flatten()
            .unwrap_or_else(|| DEFAULT_TEXT_GENERATION_REASONING_EFFORT.to_string());
        let service_tier = if resolved.is_some() || fell_back {
            None
        } else {
            get_codex_service_tier_option_value(serde_json::to_value(selection).ok().as_ref())
                .filter(|tier| !tier.is_empty())
        };
        let binary = match config.binary_path.as_str() {
            "" => "codex",
            binary => binary,
        };
        // The credential lease in `managed` lasts until this run ends.
        let managed = match &self.gateway {
            Some(gateway) => gateway.for_background().await,
            None => None,
        };
        if let (Some(gateway), None) = (&self.gateway, &managed)
            && let Some(refusal) = gateway.without_gateway().await
        {
            return Err(text_generation_error(operation, refusal, None));
        }
        let mut env = environment.clone();
        env.entry("CODEX_INTERNAL_ORIGINATOR_OVERRIDE".to_string())
            .or_insert_with(|| CODEX_CLIENT_NAME.to_string());
        if let Some((launch, _)) = &managed {
            env.extend(launch.environment.iter().cloned());
        }
        if !config.home_path.is_empty() {
            env.insert(
                "CODEX_HOME".to_string(),
                ortres_paths::expand_home_path(&config.home_path, &home_directory()),
            );
        }
        let enabled_mcp_servers = self
            .list_enabled_mcp_servers(
                binary,
                &request.cwd,
                &env,
                codex_mcp_list_launch_args(Some(&launch_args)),
            )
            .await;
        let mcp_servers_off = codex_mcp_servers_off(&enabled_mcp_servers);
        let exec_launch_args = codex_exec_launch_args(Some(&launch_args));
        // A launch-arg mcp_servers={...} table replaces ours and can re-enable dotted names.
        let launch_args_set_mcp_table = exec_launch_args.iter().any(|arg| sets_mcp_table(arg));

        let mut args = vec!["exec".to_string()];
        // Before launch args: a later table would replace servers their -c flags define.
        if let Some(off) = &mcp_servers_off {
            args.extend(["--config".to_string(), off.clone()]);
        }
        args.extend(exec_launch_args);
        if let Some((launch, _)) = &managed {
            args.extend(launch.args.iter().cloned());
        }
        // A user's MCP server could act on the text-generation prompt.
        args.extend(CODEX_NO_PLUGIN_ARGS.map(str::to_string));
        if let Some(off) = mcp_servers_off.filter(|_| launch_args_set_mcp_table) {
            args.extend(["--config".to_string(), off]);
        }
        // After launch args, so a launch arg's enabled=true cannot turn a server back on.
        args.extend(codex_mcp_server_off_flags(&enabled_mcp_servers));
        args.extend(
            [
                "--ephemeral",
                "--skip-git-repo-check",
                "-s",
                "read-only",
                "--model",
                &model,
                "--config",
                &format!("model_reasoning_effort=\"{reasoning_effort}\""),
                // Current Codex gives hooks precedence over the historical codex_hooks alias.
                "--config",
                "features.codex_hooks=false",
                "--config",
                "features.hooks=false",
            ]
            .map(str::to_string),
        );
        if let Some(tier) = service_tier {
            args.extend(["--config".to_string(), format!("service_tier=\"{tier}\"")]);
        }
        args.extend(
            [
                "--output-schema",
                schema_path,
                "--output-last-message",
                output_path,
            ]
            .map(str::to_string),
        );
        for image_path in image_paths {
            args.extend(["--image".to_string(), image_path.clone()]);
        }
        args.push("-".to_string());

        let output = run_cli(
            &self.services.spawner,
            "codex",
            operation,
            CliCommand {
                binary: binary.to_string(),
                args,
                cwd: request.cwd.clone(),
                lookup_env: environment,
                env,
            },
            request.prompt.clone(),
        )
        .await?;
        if output.exit_code == 0 {
            return Ok(());
        }
        let stderr = js_trim(&output.stderr);
        let detail = if stderr.is_empty() {
            js_trim(&output.stdout)
        } else {
            stderr
        };
        Err(text_generation_error(
            operation,
            if detail.is_empty() {
                format!("Codex CLI command failed with code {}.", output.exit_code)
            } else {
                format!("Codex CLI command failed: {detail}")
            },
            None,
        ))
    }

    async fn run_codex_json(&self, request: Request) -> Result<Value, TextGenerationError> {
        let operation = request.operation;
        let image_paths = self
            .materialize_image_attachments(request.attachments.as_deref())
            .await;
        let schema = write_temp_file(
            operation,
            "codex-schema",
            &request.output_schema.to_string(),
        )?;
        let output = write_temp_file(operation, "codex-output", "")?;
        let timeout_ms = request
            .investigate
            .as_ref()
            .map_or(CODEX_TIMEOUT_MS, |investigate| investigate.timeout_ms);
        tokio::time::timeout(
            Duration::from_millis(timeout_ms),
            self.run_codex_command(&request, &schema.path, &output.path, &image_paths),
        )
        .await
        .map_err(|_| text_generation_error(operation, "Codex CLI request timed out.", None))??;

        let reply = std::fs::read(&output.path).map_err(|cause| {
            text_generation_error(
                operation,
                "Failed to read Codex output file.",
                Some(cause.to_string()),
            )
        })?;
        let reply = serde_json::from_slice::<Value>(&reply).map_err(|cause| {
            text_generation_error(
                operation,
                "Codex returned invalid structured output.",
                Some(cause.to_string()),
            )
        })?;
        decode_structured_output(operation, &request.output_schema, "Codex", Some(&reply))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
