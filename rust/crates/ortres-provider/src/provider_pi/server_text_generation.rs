#![allow(dead_code)]

//! Port of `packages/provider-pi/src/server/textGeneration.ts`: one short-lived Pi per request.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::pi_rpc::resolve_pi_model_slug;
use crate::provider_core::server_compatibility::{
    BrokenVersionDetailInput, ProviderCompatibilityLookup, broken_version_detail,
};
use crate::provider_core::server_text_generation_operations::{
    BranchNames, ProviderTextGeneration, Request, Runner, decode_json_reply, from_runner,
    without_investigation,
};
use crate::provider_core::server_text_generation_utils::TextGenerationError;
use crate::provider_options::get_model_selection_string_option_value;
use crate::provider_pi::server_flavor::PiFlavor;
use crate::provider_pi::settings::PiSettings;
use crate::server_gateway::PiGatewaySourceTrait;
use crate::server_mcp_injection::{
    BuildPiRpcLaunchInput, PiLaunchArgsResolution, build_pi_rpc_launch, resolve_pi_launch_args,
};
use crate::server_model_capabilities::is_pi_thinking_level;
use crate::server_rpc::{
    PiRpcConnection, PiRpcRequestError, PiRpcSpawnOptions, ResolveSpawnCommandFn, host_platform,
    make_pi_rpc_connection, pi_record_field, pi_record_string,
};
use crate::server_status::{
    LogWarningFn, SpawnAndCollectFn, parse_generic_cli_version, run_pi_version_command,
};

const PI_TIMEOUT: Duration = Duration::from_secs(180);
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(4);

/// `piTurnErrorDetail`: Pi's text is the provider's raw response and can echo credentials, so
/// only a leading HTTP status reaches the detail.
pub fn pi_turn_error_detail(error_message: Option<&str>) -> String {
    let status = error_message.and_then(|message| {
        let bytes = message.as_bytes();
        let http = bytes.len() >= 3
            && matches!(bytes[0], b'4' | b'5')
            && bytes[1].is_ascii_digit()
            && bytes[2].is_ascii_digit()
            && bytes
                .get(3)
                .is_none_or(|next| !(next.is_ascii_alphanumeric() || *next == b'_'));
        http.then(|| &message[..3])
    });
    match status {
        Some(status) => {
            format!("Pi could not generate text: the model provider returned HTTP {status}.")
        }
        None => "Pi could not generate text: the model provider reported an error.".to_string(),
    }
}

/// Keeps the error of the latest assistant message only, since Pi can retry and still answer.
fn track_turn_error(event: &Value, turn_error: &mut Option<String>) {
    if pi_record_string(event, "type") != Some("message_end") {
        return;
    }
    let Some(message) = pi_record_field(event, "message")
        .filter(|message| pi_record_string(message, "role") == Some("assistant"))
    else {
        return;
    };
    *turn_error = (pi_record_string(message, "stopReason") == Some("error"))
        .then(|| pi_turn_error_detail(pi_record_string(message, "errorMessage")));
}

/// What the runner starts processes and reads policy with.
#[derive(Clone)]
pub struct PiTextGenerationDeps {
    pub resolve_spawn: ResolveSpawnCommandFn,
    pub spawn_and_collect: SpawnAndCollectFn,
    pub compatibility: Arc<ProviderCompatibilityLookup>,
    pub log_warning: LogWarningFn,
}

pub struct PiTextGenerationInput {
    pub deps: PiTextGenerationDeps,
    pub settings: PiSettings,
    pub environment: HashMap<String, String>,
    pub gateway_source: Arc<dyn PiGatewaySourceTrait>,
    pub flavor: PiFlavor,
}

fn text_error(request: &Request, detail: String) -> TextGenerationError {
    TextGenerationError {
        operation: request.operation.as_str().to_string(),
        detail,
        cause: None,
    }
}

fn failed(request: &Request, cause: String) -> TextGenerationError {
    TextGenerationError {
        cause: Some(cause),
        ..text_error(request, "Pi text generation failed.".to_string())
    }
}

/// Rejects a Pi whose version cannot take a thinking level.
async fn check_version(
    input: &PiTextGenerationInput,
    request: &Request,
) -> Result<(), TextGenerationError> {
    let flavor = &input.flavor;
    let probe = run_pi_version_command(
        &input.deps.spawn_and_collect,
        &input.settings,
        &input.environment,
        Some(&request.cwd),
        flavor,
    );
    let version = match tokio::time::timeout(VERSION_PROBE_TIMEOUT, probe).await {
        Ok(Ok(result)) if result.code == 0 => {
            parse_generic_cli_version(&format!("{}\n{}", result.stdout, result.stderr))
        }
        Ok(Ok(_)) | Err(_) => None,
        Ok(Err(cause)) => return Err(failed(request, cause)),
    };
    let broken = match version {
        None => Some(format!(
            "Ortres could not determine the {} version. Update {} and try again.",
            flavor.display_name, flavor.display_name
        )),
        Some(version) => {
            let advisory = (input.deps.compatibility)(flavor.driver_kind, &version);
            broken_version_detail(BrokenVersionDetailInput {
                name: flavor.display_name.to_string(),
                version,
                advisory,
                action: None,
            })
        }
    };
    broken.map_or(Ok(()), |detail| Err(text_error(request, detail)))
}

async fn send(connection: &PiRpcConnection, record: Value) -> Result<Value, PiRpcRequestError> {
    connection.request(&record, None).await
}

/// Selects the model and level, prompts, and reads the reply.
async fn converse(
    connection: &PiRpcConnection,
    request: &Request,
    thinking: Option<&str>,
    log_warning: &LogWarningFn,
) -> Result<String, TextGenerationError> {
    let rpc_failed = |error: PiRpcRequestError| failed(request, error.to_string());
    let model = request.model_selection.model.as_str();
    if model != "default" {
        // Reject unusable custom slugs; silently using Pi's default would misreport the model.
        let inventory = send(connection, json!({"type": "get_available_models"}))
            .await
            .ok();
        let models = inventory
            .as_ref()
            .and_then(|data| pi_record_field(data, "models"))
            .unwrap_or(&Value::Null);
        let Some((provider, model_id)) = resolve_pi_model_slug(model, models) else {
            return Err(text_error(
                request,
                format!("Pi model '{model}' must use provider/model format."),
            ));
        };
        send(connection, json!({"type": "set_model", "provider": provider, "modelId": model_id}))
            .await
            .map_err(|error| match error {
                // Model discovery loads extensions that this background helper disables.
                PiRpcRequestError::Rpc(rpc) if rpc.operation == "set_model" => {
                    let raw = rpc.detail.as_deref().unwrap_or("unknown error");
                    TextGenerationError {
                        cause: Some(rpc.to_string()),
                        ..text_error(
                            request,
                            format!(
                                "Pi rejected model '{model}': {raw}. If the model comes from a Pi extension or package, text generation cannot use it because it runs Pi with --no-extensions. Pick a built-in Pi model or one defined in Pi's models.json."
                            ),
                        )
                    }
                }
                other => rpc_failed(other),
            })?;
    }
    if let Some(level) = thinking {
        // Pi rejects xhigh/max for models without a thinkingLevelMap entry; a stale saved level
        // falls back to Pi's default instead of failing the whole generation.
        if let Err(error) = send(
            connection,
            json!({"type": "set_thinking_level", "level": level}),
        )
        .await
        {
            // `Effect.ignoreCause({ log: true })`.
            log_warning(&error.to_string(), Value::Null);
        }
    }
    send(
        connection,
        json!({"type": "prompt", "message": request.prompt}),
    )
    .await
    .map_err(rpc_failed)?;
    let mut turn_error = None;
    loop {
        let event = match connection.next_event().await {
            Some(Ok(event)) => Value::Object(event),
            Some(Err(error)) => return Err(failed(request, error.to_string())),
            None => return Err(failed(request, "pi closed its event stream".to_string())),
        };
        if pi_record_string(&event, "type") == Some("agent_settled") {
            break;
        }
        track_turn_error(&event, &mut turn_error);
    }
    let data = send(connection, json!({"type": "get_last_assistant_text"}))
        .await
        .map_err(rpc_failed)?;
    let text = pi_record_string(&data, "text").unwrap_or_default().trim();
    if text.is_empty() {
        return Err(text_error(
            request,
            turn_error.unwrap_or_else(|| "Pi returned empty output.".to_string()),
        ));
    }
    Ok(text.to_string())
}

async fn generate(
    input: &PiTextGenerationInput,
    request: &Request,
) -> Result<Value, TextGenerationError> {
    let thinking =
        get_model_selection_string_option_value(Some(&request.model_selection), "thinking")
            .filter(|level| is_pi_thinking_level(level));
    if thinking.is_some() {
        check_version(input, request).await?;
    }
    let launch_args = match resolve_pi_launch_args(&input.settings.launch_args) {
        PiLaunchArgsResolution::Ok { args } => args,
        PiLaunchArgsResolution::Err { message } => return Err(text_error(request, message)),
    };
    // Only T3's gateway-only extension loads; user extensions stay off.
    let (gateway, _lease) = input.gateway_source.for_background().await.unzip();
    let launch = build_pi_rpc_launch(&BuildPiRpcLaunchInput {
        launch_args,
        environment: input.environment.clone(),
        ephemeral: true,
        short_lived: true,
        disable_extensions: true,
        // Background naming/content helpers must never mutate the workspace.
        disable_tools: true,
        gateway: gateway.as_ref().map(|found| found.launch.clone()),
        gateway_extension_path: gateway.as_ref().map(|found| found.extension_path.clone()),
        ..BuildPiRpcLaunchInput::default()
    });
    let options = PiRpcSpawnOptions {
        command: if input.settings.binary_path.is_empty() {
            input.flavor.binary_name.to_string()
        } else {
            input.settings.binary_path.clone()
        },
        args: launch.args,
        cwd: Some(request.cwd.clone()),
        env: launch.env,
    };
    let connection = make_pi_rpc_connection(&input.deps.resolve_spawn, &options, host_platform())
        .await
        .map_err(|error| failed(request, error.to_string()))?;
    let reply = converse(
        &connection,
        request,
        thinking.as_deref(),
        &input.deps.log_warning,
    )
    .await;
    connection.terminate().await;
    decode_json_reply(request.operation, &request.output_schema, "Pi", &reply?)
}

fn runner(input: PiTextGenerationInput) -> Runner {
    let input = Arc::new(input);
    Arc::new(move |request| {
        let input = Arc::clone(&input);
        Box::pin(async move {
            // Dropping the generation at the limit stops its Pi.
            tokio::time::timeout(PI_TIMEOUT, generate(&input, &request))
                .await
                .unwrap_or_else(|_| Err(text_error(&request, "Pi request timed out.".to_string())))
        })
    })
}

/// `makePiTextGeneration`.
pub fn make_pi_text_generation(
    input: PiTextGenerationInput,
    branch_names: Arc<dyn BranchNames>,
) -> ProviderTextGeneration {
    from_runner(without_investigation("Pi", runner(input)), branch_names)
}

#[cfg(test)]
#[path = "server_text_generation_tests.rs"]
mod tests;
