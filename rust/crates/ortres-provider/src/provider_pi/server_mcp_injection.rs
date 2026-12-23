#![allow(dead_code)]

//! Port of `packages/provider-pi/src/server/mcpInjection.ts` (443 lines).
//! Slice 2 of #1432 (C8). Launch-arg validation, extension materialization,
//! gateway model projection, tool-profile resolution, and RPC launch building.
//! Extension sources/filenames and env names come from the merged
//! `server_gateway_extension_source` port; the MCP extension source constants
//! are carried locally because `mcpExtensionSource.ts` is not ported yet
//! (its source string is only used as materialize content).

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::Path;

use serde_json::{Value, json};

use crate::provider_core::server_inference_gateway::ManagedInferenceServer;
use crate::provider_pi::settings::ToolProfile;
use crate::server_gateway_extension_source::{
    PI_T3_GATEWAY_EXTENSION_FILENAME, PI_T3_GATEWAY_EXTENSION_SOURCE, T3_GATEWAY_MODELS_ENV,
    T3_GATEWAY_PROVIDER_ENV, T3_GATEWAY_TOKEN_ENV, T3_GATEWAY_URL_ENV,
};
use crate::server_mcp_session::{InferenceGatewayCredential, McpProviderSessionConfig};

/// `PI_T3_MCP_EXTENSION_FILENAME` (`mcpExtensionSource.ts` line 11).
pub const PI_T3_MCP_EXTENSION_FILENAME: &str = "pi-t3-mcp-extension.ts";
/// `T3_MCP_URL_ENV`.
pub const T3_MCP_URL_ENV: &str = "T3_MCP_URL";
/// `T3_MCP_BEARER_ENV`.
pub const T3_MCP_BEARER_ENV: &str = "T3_MCP_BEARER_TOKEN";
/// `T3_PI_RUNTIME_MODE_ENV`.
pub const T3_PI_RUNTIME_MODE_ENV: &str = "T3_PI_RUNTIME_MODE";
/// `T3_PI_MCP_EXTENSION_PATH_ENV`.
pub const T3_PI_MCP_EXTENSION_PATH_ENV: &str = "T3_PI_MCP_EXTENSION_PATH";
/// `T3_PI_TOOL_PROFILE_ENV`.
pub const T3_PI_TOOL_PROFILE_ENV: &str = "T3_PI_TOOL_PROFILE";

/// `PI_T3_MCP_EXTENSION_SOURCE` materialize content: the completed template
/// from the `mcpExtensionSource` port (slice 15, building on #2178 part 1).
/// Materialization calls `pi_t3_mcp_extension_source()`; this const is kept
/// for the filename/env free surface slice 2 established.
pub fn pi_t3_mcp_extension_source_content() -> String {
    crate::provider_pi_mcp_extension_source::pi_t3_mcp_extension_source()
}

const RESERVED_PI_LAUNCH_ARGUMENTS: &[&str] = &[
    "--continue",
    "-c",
    "--export",
    "--fork",
    "--help",
    "-h",
    "--list-models",
    "--mode",
    "--no-session",
    "--print",
    "-p",
    "--resume",
    "-r",
    "--session",
    "--session-id",
    "--version",
    "-v",
];

/// `PI_ARGUMENTS_WITH_VALUES` (lines 50–72).
pub const PI_ARGUMENTS_WITH_VALUES: &[&str] = &[
    "--api-key",
    "--append-system-prompt",
    "--exclude-tools",
    "-xt",
    "--extension",
    "-e",
    "--model",
    "--models",
    "--name",
    "-n",
    "--prompt-template",
    "--provider",
    "--session-dir",
    "--skill",
    "--system-prompt",
    "--theme",
    "--thinking",
    "--tools",
    "-t",
    "--tui-mode",
    "--use-theme",
];

const PI_ARGUMENTS_WITHOUT_VALUES: &[&str] = &[
    "--approve",
    "-a",
    "--no-approve",
    "-na",
    "--no-builtin-tools",
    "-nbt",
    "--no-context-files",
    "-nc",
    "--no-extensions",
    "-ne",
    "--no-prompt-templates",
    "-np",
    "--no-skills",
    "-ns",
    "--no-themes",
    "--no-tools",
    "-nt",
    "--offline",
    "--verbose",
];

/// `PiLaunchArgsResolution` (lines 96–98).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PiLaunchArgsResolution {
    Ok { args: Vec<String> },
    Err { message: String },
}

fn reserved_pi_argument(arg: &str) -> Option<&'static str> {
    for reserved in RESERVED_PI_LAUNCH_ARGUMENTS {
        if arg == *reserved
            || (reserved.starts_with("--") && arg.starts_with(&format!("{reserved}=")))
        {
            return Some(reserved);
        }
    }
    None
}

fn normalize_pi_built_in_equals_arguments(args: &[String]) -> Vec<String> {
    let mut result = Vec::with_capacity(args.len());
    for arg in args {
        match arg.find('=') {
            Some(index) if index > 0 => {
                let option = &arg[..index];
                if PI_ARGUMENTS_WITH_VALUES.contains(&option) {
                    result.push(option.to_string());
                    result.push(arg[index + 1..].to_string());
                } else {
                    result.push(arg.clone());
                }
            }
            _ => result.push(arg.clone()),
        }
    }
    result
}

/// `resolvePiLaunchArgs` (lines 118–175).
pub fn resolve_pi_launch_args(launch_args: &str) -> PiLaunchArgsResolution {
    // Pi treats equals-form tokens as extension flags; split only known built-ins.
    let args = normalize_pi_built_in_equals_arguments(&ortres_shared::cli_args::tokenize_cli_args(
        Some(launch_args),
    ));
    let mut has_provider = false;
    let mut has_model = false;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if let Some(reserved) = reserved_pi_argument(arg) {
            return PiLaunchArgsResolution::Err {
                message: format!(
                    "Pi launch argument '{reserved}' is controlled by Ortres and cannot be overridden."
                ),
            };
        }
        if arg == "--" {
            return PiLaunchArgsResolution::Err {
                message: "Pi launch arguments cannot include positional prompts.".to_string(),
            };
        }
        if PI_ARGUMENTS_WITH_VALUES.contains(&arg.as_str()) {
            let Some(value) = args.get(index + 1) else {
                return PiLaunchArgsResolution::Err {
                    message: format!("Pi launch argument '{arg}' requires a value."),
                };
            };
            let _ = value;
            if arg == "--provider" {
                has_provider = true;
            }
            if arg == "--model" {
                has_model = true;
            }
            index += 2;
            continue;
        }
        if PI_ARGUMENTS_WITHOUT_VALUES.contains(&arg.as_str())
            || (arg.starts_with("--") && arg.contains('='))
        {
            index += 1;
            continue;
        }
        if arg.starts_with("--") {
            // Arbitrary extension flags may consume one following non-flag token.
            if let Some(next) = args.get(index + 1)
                && !next.starts_with('-')
                && !next.starts_with('@')
            {
                index += 1;
            }
            index += 1;
            continue;
        }
        if arg.starts_with('-') {
            return PiLaunchArgsResolution::Err {
                message: format!("Pi launch argument '{arg}' is not supported by Ortres."),
            };
        }
        return PiLaunchArgsResolution::Err {
            message: format!("Pi launch arguments cannot include positional prompt '{arg}'."),
        };
    }
    if has_provider && !has_model {
        return PiLaunchArgsResolution::Err {
            message: "Pi launch argument '--provider' requires '--model'.".to_string(),
        };
    }
    PiLaunchArgsResolution::Ok { args }
}

fn bearer_token_from_authorization_header(header: &str) -> &str {
    header.strip_prefix("Bearer ").unwrap_or(header)
}

fn normalized_pi_path(value: &str) -> String {
    value.replace('\\', "/").trim_end_matches('/').to_string()
}

fn has_explicit_extension(args: &[String], extension_path: &str) -> bool {
    let wanted = normalized_pi_path(extension_path);
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg != "--extension" && arg != "-e" {
            index += 1;
            continue;
        }
        if let Some(configured) = args.get(index + 1)
            && normalized_pi_path(configured) == wanted
        {
            return true;
        }
        index += 2;
    }
    false
}

fn without_explicit_extensions(args: &[String]) -> Vec<String> {
    let mut filtered: Vec<String> = Vec::with_capacity(args.len());
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--extension" || arg == "-e" {
            index += 2;
            continue;
        }
        if arg.starts_with("--extension=") || arg.starts_with("-e=") {
            index += 1;
            continue;
        }
        filtered.push(arg.clone());
        index += 1;
    }
    filtered
}

fn without_tool_selection_args(args: &[String]) -> Vec<String> {
    let mut filtered: Vec<String> = Vec::with_capacity(args.len());
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if matches!(arg.as_str(), "--tools" | "-t" | "--exclude-tools" | "-xt") {
            index += 2;
            continue;
        }
        if matches!(
            arg.as_str(),
            "--no-tools" | "-nt" | "--no-builtin-tools" | "-nbt"
        ) || arg.starts_with("--tools=")
            || arg.starts_with("-t=")
            || arg.starts_with("--exclude-tools=")
            || arg.starts_with("-xt=")
        {
            index += 1;
            continue;
        }
        filtered.push(arg.clone());
        index += 1;
    }
    filtered
}

fn pi_t3_mcp_extension_dest_path(cache_dir: &str) -> String {
    format!(
        "{}/{}",
        cache_dir.replace('\\', "/"),
        PI_T3_MCP_EXTENSION_FILENAME
    )
}

fn materialize_source(dest: &str, source: &str) -> io::Result<String> {
    // A missing file is stale even when its read-default would equal an empty source.
    let existing = std::fs::read_to_string(dest).ok();
    if existing.as_deref() != Some(source) {
        std::fs::write(dest, source)?;
    }
    Ok(dest.to_string())
}

fn unique_staging_dir(parent: &str) -> io::Result<String> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    for _ in 0..100 {
        let candidate = Path::new(parent).join(format!(
            ".staging-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        match std::fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate.to_string_lossy().into_owned()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a staging directory",
    ))
}

/// `materializePiT3McpExtension` (lines 251–271): stage in a per-call
/// directory and rename so concurrent readers never see a partial file.
pub fn materialize_pi_t3_mcp_extension(cache_dir: &str) -> io::Result<String> {
    std::fs::create_dir_all(cache_dir)?;
    let dest = pi_t3_mcp_extension_dest_path(cache_dir);
    let source = pi_t3_mcp_extension_source_content();
    let existing = std::fs::read_to_string(&dest).ok();
    if existing.as_deref() != Some(source.as_str()) {
        // Concurrent pi launches read this file: stage it in a per-call directory
        // and rename so readers and other writers never see a partial file.
        let staging_dir = unique_staging_dir(cache_dir)?;
        let staging = format!(
            "{}/{}",
            staging_dir.replace('\\', "/"),
            PI_T3_MCP_EXTENSION_FILENAME
        );
        let result = std::fs::write(&staging, &source).and_then(|()| {
            let mut last_error = None;
            for _ in 0..=3 {
                match std::fs::rename(&staging, &dest) {
                    Ok(()) => return Ok(()),
                    Err(error) => last_error = Some(error),
                }
            }
            Err(last_error.unwrap_or_else(|| io::Error::other("rename staged extension")))
        });
        let _ = std::fs::remove_dir_all(&staging_dir);
        result?;
    }
    Ok(dest)
}

/// For discovery and text generation, which run without T3's full extension.
/// `materializePiT3GatewayExtension` (lines 274–283).
pub fn materialize_pi_t3_gateway_extension(cache_dir: &str) -> io::Result<String> {
    std::fs::create_dir_all(cache_dir)?;
    materialize_source(
        &format!(
            "{}/{}",
            cache_dir.replace('\\', "/"),
            PI_T3_GATEWAY_EXTENSION_FILENAME
        ),
        PI_T3_GATEWAY_EXTENSION_SOURCE,
    )
}

/// `PiGatewayLaunch` (lines 285–288).
#[derive(Debug, Clone, PartialEq)]
pub struct PiGatewayLaunch {
    pub server: ManagedInferenceServer,
    pub credential: InferenceGatewayCredential,
}

fn pi_gateway_provider_name(server_id: &str) -> String {
    format!("t3-{server_id}")
}

const PI_THINKING_LEVELS: [&str; 6] = ["minimal", "low", "medium", "high", "xhigh", "max"];
// Pi's documented defaults for a model that does not say.
const PI_DEFAULT_CONTEXT_WINDOW: i64 = 128_000;
const PI_DEFAULT_MAX_TOKENS: i64 = 16_384;

/// Pi model configs for registerProvider; a level the server does not advertise is unsupported.
pub fn pi_gateway_models(server: &ManagedInferenceServer) -> Value {
    let models: Vec<Value> = server
        .models
        .iter()
        .map(|model| {
            let efforts: HashSet<&str> = model
                .reasoning_efforts
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .map(String::as_str)
                .collect();
            let context_window = model.context_window.unwrap_or(PI_DEFAULT_CONTEXT_WINDOW);
            let max_tokens = model
                .max_output_tokens
                .unwrap_or(PI_DEFAULT_MAX_TOKENS)
                .min(model.context_window.unwrap_or(i64::MAX));
            let mut entry = json!({
                "id": model.id,
                "name": format!("{} ({})", model.id, server.display_name),
                "reasoning": !efforts.is_empty(),
                "input": if model.images == Some(false) { json!(["text"]) } else { json!(["text", "image"]) },
                "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0 },
                "contextWindow": context_window,
                "maxTokens": max_tokens,
            });
            if !efforts.is_empty() {
                let thinking_level_map: serde_json::Map<String, Value> = PI_THINKING_LEVELS
                    .iter()
                    .map(|level| {
                        (
                            (*level).to_string(),
                            if efforts.contains(level) {
                                json!(level.to_string())
                            } else {
                                Value::Null
                            },
                        )
                    })
                    .collect();
                entry["thinkingLevelMap"] = Value::Object(thinking_level_map);
            }
            entry
        })
        .collect();
    Value::Array(models)
}

/// An explicit profile wins; "auto" follows the instance's link to an enabled inference server.
pub fn resolve_pi_tool_profile(
    setting: ToolProfile,
    linked_to_inference_server: bool,
) -> ToolProfile {
    if setting != ToolProfile::Auto {
        return setting;
    }
    // GLM-5.3-Flash passed as many mcp-tool-use cases with lean as with full (evals/mcp-tool-use).
    if linked_to_inference_server {
        ToolProfile::Lean
    } else {
        ToolProfile::Full
    }
}

fn tool_profile_str(profile: ToolProfile) -> &'static str {
    match profile {
        ToolProfile::Auto => "auto",
        ToolProfile::Full => "full",
        ToolProfile::Lean => "lean",
    }
}

fn runtime_mode_env_value(runtime_mode: &str) -> &'static str {
    match runtime_mode {
        "auto-accept-edits" => "auto-accept-edits",
        "full-access" => "full-access",
        _ => "approval-required",
    }
}

/// `buildPiRpcLaunch` input (lines 333–350).
#[derive(Clone, Default)]
pub struct BuildPiRpcLaunchInput {
    pub launch_args: Vec<String>,
    pub environment: HashMap<String, String>,
    pub mcp_session: Option<McpProviderSessionConfig>,
    pub extension_path: Option<String>,
    pub session_path: Option<String>,
    pub ephemeral: bool,
    // T3 stops these processes as soon as they answer. They run --offline because Pi's startup
    // catalog refresh renews expired OAuth tokens, and a stop mid-request loses the rotated one.
    pub short_lived: bool,
    pub disable_extensions: bool,
    pub disable_tools: bool,
    /// A managed inference server: registered in Pi as `t3-<serverId>` through T3's gateway.
    pub gateway: Option<PiGatewayLaunch>,
    /// Loaded alone, even under --no-extensions, when T3's full extension is not.
    pub gateway_extension_path: Option<String>,
    pub runtime_mode: Option<String>,
    pub tool_profile: Option<ToolProfile>,
}

/// `buildPiRpcLaunch` output (lines 351–355).
#[derive(Debug, Clone, PartialEq)]
pub struct PiRpcLaunch {
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub t3_extension: bool,
}

/// `buildPiRpcLaunch` (lines 333–443).
pub fn build_pi_rpc_launch(input: &BuildPiRpcLaunchInput) -> PiRpcLaunch {
    let has_t3_extension = !input.disable_extensions && input.extension_path.is_some();
    let has_t3_mcp = has_t3_extension && input.mcp_session.is_some();
    let extension_safe_args = if input.disable_extensions {
        without_explicit_extensions(&input.launch_args)
    } else {
        input.launch_args.clone()
    };
    let launch_args = if input.disable_tools {
        without_tool_selection_args(&extension_safe_args)
    } else {
        extension_safe_args
    };
    let mut args: Vec<String> = vec!["--mode".to_string(), "rpc".to_string()];
    if input.ephemeral {
        args.push("--no-session".to_string());
    } else if let Some(session_path) = &input.session_path {
        args.push("--session".to_string());
        args.push(session_path.clone());
    }
    args.extend(launch_args.iter().cloned());
    if input.short_lived && !launch_args.iter().any(|arg| arg == "--offline") {
        args.push("--offline".to_string());
    }
    // Restrictions must follow launch args so user flags cannot re-enable unattended tools/extensions.
    if input.disable_extensions {
        args.push("--no-extensions".to_string());
    }
    if input.disable_tools {
        args.push("--no-tools".to_string());
    }
    if has_t3_extension
        && let Some(extension_path) = &input.extension_path
        && !has_explicit_extension(&args, extension_path)
    {
        args.push("--extension".to_string());
        args.push(extension_path.clone());
    }
    let gateway_carrier: Option<&'static str> = if has_t3_extension {
        Some("full")
    } else if input.gateway.is_some() && input.gateway_extension_path.is_some() {
        Some("gateway-only")
    } else {
        None
    };
    if gateway_carrier == Some("gateway-only")
        && let Some(gateway_extension_path) = &input.gateway_extension_path
    {
        args.push("--extension".to_string());
        args.push(gateway_extension_path.clone());
    }
    let mut environment = input.environment.clone();
    // MCP credentials belong to this T3 session; discard inherited server/parent credentials.
    for name in [
        T3_GATEWAY_URL_ENV,
        T3_GATEWAY_TOKEN_ENV,
        T3_GATEWAY_PROVIDER_ENV,
        T3_GATEWAY_MODELS_ENV,
    ] {
        environment.remove(name);
    }
    environment.remove(T3_MCP_URL_ENV);
    environment.remove(T3_MCP_BEARER_ENV);
    environment.remove(T3_PI_MCP_EXTENSION_PATH_ENV);
    environment.remove(T3_PI_TOOL_PROFILE_ENV);

    if has_t3_extension {
        if let Some(extension_path) = &input.extension_path {
            environment.insert(
                T3_PI_MCP_EXTENSION_PATH_ENV.to_string(),
                extension_path.clone(),
            );
        }
        if let Some(runtime_mode) = &input.runtime_mode {
            environment.insert(
                T3_PI_RUNTIME_MODE_ENV.to_string(),
                runtime_mode_env_value(runtime_mode).to_string(),
            );
        }
    }
    if has_t3_mcp {
        if let Some(tool_profile) = &input.tool_profile {
            environment.insert(
                T3_PI_TOOL_PROFILE_ENV.to_string(),
                tool_profile_str(tool_profile.clone()).to_string(),
            );
        }
        if let Some(mcp_session) = &input.mcp_session {
            environment.insert(T3_MCP_URL_ENV.to_string(), mcp_session.endpoint.clone());
            environment.insert(
                T3_MCP_BEARER_ENV.to_string(),
                bearer_token_from_authorization_header(&mcp_session.authorization_header)
                    .to_string(),
            );
        }
    }
    if gateway_carrier.is_some()
        && let Some(gateway) = &input.gateway
    {
        environment.insert(
            T3_GATEWAY_URL_ENV.to_string(),
            gateway.credential.base_url.clone(),
        );
        environment.insert(
            T3_GATEWAY_TOKEN_ENV.to_string(),
            gateway.credential.token.clone(),
        );
        environment.insert(
            T3_GATEWAY_PROVIDER_ENV.to_string(),
            pi_gateway_provider_name(&gateway.server.server_id),
        );
        environment.insert(
            T3_GATEWAY_MODELS_ENV.to_string(),
            serde_json::to_string(&pi_gateway_models(&gateway.server)).unwrap_or_default(),
        );
    }
    PiRpcLaunch {
        args,
        env: environment,
        t3_extension: has_t3_extension,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::provider_core::server_inference_gateway::ManagedInferenceModel;

    fn mcp_session() -> McpProviderSessionConfig {
        McpProviderSessionConfig {
            environment_id: "environment-pi-t3-mcp".to_string(),
            thread_id: "thread-pi-t3-mcp".to_string(),
            provider_session_id: "mcp-session-pi".to_string(),
            provider_instance_id: "pi".to_string(),
            project_id: None,
            agent_profile_id: None,
            endpoint: "http://127.0.0.1:43123/mcp".to_string(),
            authorization_header: "Bearer secret-pi-token".to_string(),
            browser_tools_available: true,
            capabilities: None,
            agent_device_environment: None,
            inference_gateway: None,
            has_pending_wake: None,
        }
    }

    fn gateway() -> PiGatewayLaunch {
        PiGatewayLaunch {
            server: ManagedInferenceServer {
                server_id: "rtx".to_string(),
                display_name: "rtx".to_string(),
                models: vec![
                    ManagedInferenceModel {
                        id: "GLM-5.3-Flash".to_string(),
                        context_window: Some(813_056),
                        max_output_tokens: None,
                        reasoning_efforts: Some(vec![
                            "max".to_string(),
                            "high".to_string(),
                            "low".to_string(),
                        ]),
                        images: Some(true),
                    },
                    ManagedInferenceModel {
                        id: "plain".to_string(),
                        context_window: None,
                        max_output_tokens: None,
                        reasoning_efforts: None,
                        images: Some(false),
                    },
                    // Nobody checked: Pi sends images, so a text-only server refuses them visibly.
                    ManagedInferenceModel {
                        id: "unchecked".to_string(),
                        context_window: None,
                        max_output_tokens: None,
                        reasoning_efforts: None,
                        images: None,
                    },
                ],
            },
            credential: InferenceGatewayCredential {
                server_id: "rtx".to_string(),
                base_url: "http://127.0.0.1:43123/inference/rtx/v1".to_string(),
                token: "gateway-secret".to_string(),
            },
        }
    }

    // TS: "hands a managed server's gateway to Pi through the environment only"
    #[test]
    fn hands_gateway_through_environment_only() {
        let launch = build_pi_rpc_launch(&BuildPiRpcLaunchInput {
            launch_args: vec![],
            environment: HashMap::new(),
            mcp_session: Some(mcp_session()),
            extension_path: Some("/tmp/cache/pi-t3-mcp-extension.ts".to_string()),
            gateway: Some(gateway()),
            ..BuildPiRpcLaunchInput::default()
        });
        assert!(!launch.args.join(" ").contains("gateway-secret"));
        assert!(launch.t3_extension);
        assert_eq!(
            launch.env.get(T3_GATEWAY_URL_ENV).map(String::as_str),
            Some("http://127.0.0.1:43123/inference/rtx/v1")
        );
        assert_eq!(
            launch.env.get(T3_GATEWAY_TOKEN_ENV).map(String::as_str),
            Some("gateway-secret")
        );
        assert_eq!(
            launch.env.get(T3_GATEWAY_PROVIDER_ENV).map(String::as_str),
            Some("t3-rtx")
        );
        let models: Value =
            serde_json::from_str(launch.env.get(T3_GATEWAY_MODELS_ENV).expect("models env"))
                .expect("models json");
        assert_eq!(
            models,
            json!([
                {
                    "id": "GLM-5.3-Flash",
                    "name": "GLM-5.3-Flash (rtx)",
                    "reasoning": true,
                    "thinkingLevelMap": {
                        "minimal": null,
                        "low": "low",
                        "medium": null,
                        "high": "high",
                        "xhigh": null,
                        "max": "max",
                    },
                    "input": ["text", "image"],
                    "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0 },
                    "contextWindow": 813056,
                    "maxTokens": 16384,
                },
                {
                    "id": "plain",
                    "name": "plain (rtx)",
                    "reasoning": false,
                    "input": ["text"],
                    "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0 },
                    "contextWindow": 128000,
                    "maxTokens": 16384,
                },
                {
                    "id": "unchecked",
                    "name": "unchecked (rtx)",
                    "reasoning": false,
                    "input": ["text", "image"],
                    "cost": { "input": 0, "output": 0, "cacheRead": 0, "cacheWrite": 0 },
                    "contextWindow": 128000,
                    "maxTokens": 16384,
                },
            ])
        );
    }

    // TS: "loads only the gateway extension for background processes and drops stale credentials"
    #[test]
    fn loads_only_gateway_extension_for_background() {
        let launch = build_pi_rpc_launch(&BuildPiRpcLaunchInput {
            launch_args: vec![
                "--extension".to_string(),
                "/home/user/.pi/agent/extensions/demo.ts".to_string(),
            ],
            environment: HashMap::from([(
                T3_GATEWAY_TOKEN_ENV.to_string(),
                "inherited".to_string(),
            )]),
            mcp_session: None,
            extension_path: None,
            gateway_extension_path: Some("/tmp/cache/pi-t3-gateway-extension.ts".to_string()),
            gateway: Some(gateway()),
            ephemeral: true,
            short_lived: true,
            disable_extensions: true,
            disable_tools: true,
            ..BuildPiRpcLaunchInput::default()
        });
        assert_eq!(
            launch.args,
            [
                "--mode",
                "rpc",
                "--no-session",
                "--offline",
                "--no-extensions",
                "--no-tools",
                "--extension",
                "/tmp/cache/pi-t3-gateway-extension.ts",
            ]
        );
        assert_eq!(
            launch.env.get(T3_GATEWAY_TOKEN_ENV).map(String::as_str),
            Some("gateway-secret")
        );
        assert!(!launch.t3_extension);

        let unmanaged = build_pi_rpc_launch(&BuildPiRpcLaunchInput {
            launch_args: vec![],
            environment: HashMap::from([
                (T3_GATEWAY_TOKEN_ENV.to_string(), "inherited".to_string()),
                (T3_GATEWAY_URL_ENV.to_string(), "http://x".to_string()),
            ]),
            mcp_session: None,
            extension_path: None,
            gateway_extension_path: Some("/tmp/cache/pi-t3-gateway-extension.ts".to_string()),
            ephemeral: true,
            ..BuildPiRpcLaunchInput::default()
        });
        assert_eq!(unmanaged.args, ["--mode", "rpc", "--no-session"]);
        assert!(!unmanaged.env.contains_key(T3_GATEWAY_TOKEN_ENV));
        assert!(!unmanaged.env.contains_key(T3_GATEWAY_URL_ENV));
    }

    // TS: "always adds the permission bridge and configures MCP when available"
    #[test]
    fn adds_permission_bridge_and_configures_mcp() {
        let resolved = match resolve_pi_launch_args(
            "--extension=/home/user/.pi/agent/extensions/demo.ts --session-dir=/tmp/pi-sessions --provider=anthropic --model=claude-sonnet --tools='' --name=-review --extension-flag=kept",
        ) {
            PiLaunchArgsResolution::Ok { args } => args,
            PiLaunchArgsResolution::Err { message } => panic!("expected ok: {message}"),
        };
        let launch = build_pi_rpc_launch(&BuildPiRpcLaunchInput {
            launch_args: resolved,
            environment: HashMap::from([("PATH".to_string(), "/usr/bin".to_string())]),
            mcp_session: Some(mcp_session()),
            extension_path: Some("/tmp/cache/pi-t3-mcp-extension.ts".to_string()),
            runtime_mode: Some("approval-required".to_string()),
            tool_profile: Some(ToolProfile::Lean),
            ..BuildPiRpcLaunchInput::default()
        });
        assert_eq!(
            launch.args,
            [
                "--mode",
                "rpc",
                "--extension",
                "/home/user/.pi/agent/extensions/demo.ts",
                "--session-dir",
                "/tmp/pi-sessions",
                "--provider",
                "anthropic",
                "--model",
                "claude-sonnet",
                "--tools",
                "",
                "--name",
                "-review",
                "--extension-flag=kept",
                "--extension",
                "/tmp/cache/pi-t3-mcp-extension.ts",
            ]
        );
        assert!(!launch.args.iter().any(|arg| arg == "--no-extensions"));
        assert_eq!(
            launch.env.get(T3_MCP_URL_ENV).map(String::as_str),
            Some("http://127.0.0.1:43123/mcp")
        );
        assert_eq!(
            launch.env.get(T3_MCP_BEARER_ENV).map(String::as_str),
            Some("secret-pi-token")
        );
        assert_eq!(
            launch.env.get(T3_PI_RUNTIME_MODE_ENV).map(String::as_str),
            Some("approval-required")
        );
        assert_eq!(
            launch.env.get(T3_PI_TOOL_PROFILE_ENV).map(String::as_str),
            Some("lean")
        );
        assert_eq!(
            launch
                .env
                .get(T3_PI_MCP_EXTENSION_PATH_ENV)
                .map(String::as_str),
            Some("/tmp/cache/pi-t3-mcp-extension.ts")
        );

        let permission_only = build_pi_rpc_launch(&BuildPiRpcLaunchInput {
            launch_args: vec![],
            environment: HashMap::from([
                (
                    T3_MCP_URL_ENV.to_string(),
                    "http://127.0.0.1:9999/stale".to_string(),
                ),
                (T3_MCP_BEARER_ENV.to_string(), "stale-token".to_string()),
                (
                    T3_PI_MCP_EXTENSION_PATH_ENV.to_string(),
                    "/stale/extension.ts".to_string(),
                ),
                (T3_PI_TOOL_PROFILE_ENV.to_string(), "lean".to_string()),
            ]),
            mcp_session: None,
            extension_path: Some("/tmp/cache/pi-t3-mcp-extension.ts".to_string()),
            runtime_mode: Some("auto-accept-edits".to_string()),
            ..BuildPiRpcLaunchInput::default()
        });
        assert_eq!(
            permission_only.args,
            [
                "--mode",
                "rpc",
                "--extension",
                "/tmp/cache/pi-t3-mcp-extension.ts"
            ]
        );
        assert!(!permission_only.env.contains_key(T3_MCP_URL_ENV));
        assert!(!permission_only.env.contains_key(T3_MCP_BEARER_ENV));
        assert!(!permission_only.env.contains_key(T3_PI_TOOL_PROFILE_ENV));
        assert_eq!(
            permission_only
                .env
                .get(T3_PI_RUNTIME_MODE_ENV)
                .map(String::as_str),
            Some("auto-accept-edits")
        );
        assert_eq!(
            permission_only
                .env
                .get(T3_PI_MCP_EXTENSION_PATH_ENV)
                .map(String::as_str),
            Some("/tmp/cache/pi-t3-mcp-extension.ts")
        );
    }

    // TS: resolvePiToolProfile it.each (4 cases)
    #[test]
    fn resolve_tool_profile_cases() {
        assert_eq!(
            resolve_pi_tool_profile(ToolProfile::Full, false),
            ToolProfile::Full
        );
        assert_eq!(
            resolve_pi_tool_profile(ToolProfile::Full, true),
            ToolProfile::Full
        );
        assert_eq!(
            resolve_pi_tool_profile(ToolProfile::Lean, false),
            ToolProfile::Lean
        );
        assert_eq!(
            resolve_pi_tool_profile(ToolProfile::Lean, true),
            ToolProfile::Lean
        );
        assert_eq!(
            resolve_pi_tool_profile(ToolProfile::Auto, false),
            ToolProfile::Full
        );
        assert_eq!(
            resolve_pi_tool_profile(ToolProfile::Auto, true),
            ToolProfile::Lean
        );
    }

    // TS: "forces tools and user extensions off for unattended text generation"
    // + reserved/positional rejections
    #[test]
    fn forces_tools_and_extensions_off() {
        let launch = build_pi_rpc_launch(&BuildPiRpcLaunchInput {
            launch_args: vec![
                "--tools".to_string(),
                "read,write".to_string(),
                "--extension".to_string(),
                "/home/user/.pi/agent/extensions/demo.ts".to_string(),
                "--extension=./second.ts".to_string(),
                "--provider".to_string(),
                "anthropic".to_string(),
            ],
            environment: HashMap::new(),
            mcp_session: Some(mcp_session()),
            extension_path: Some("/tmp/cache/pi-t3-mcp-extension.ts".to_string()),
            session_path: Some("/fake/persisted.jsonl".to_string()),
            ephemeral: true,
            short_lived: true,
            disable_extensions: true,
            disable_tools: true,
            ..BuildPiRpcLaunchInput::default()
        });
        assert_eq!(
            launch.args,
            [
                "--mode",
                "rpc",
                "--no-session",
                "--provider",
                "anthropic",
                "--offline",
                "--no-extensions",
                "--no-tools",
            ]
        );
        let already_offline = build_pi_rpc_launch(&BuildPiRpcLaunchInput {
            launch_args: vec!["--offline".to_string()],
            environment: HashMap::new(),
            mcp_session: None,
            extension_path: None,
            ephemeral: true,
            short_lived: true,
            ..BuildPiRpcLaunchInput::default()
        });
        assert_eq!(
            already_offline.args,
            ["--mode", "rpc", "--no-session", "--offline"]
        );
        assert_eq!(
            resolve_pi_launch_args("--mode text"),
            PiLaunchArgsResolution::Err {
                message:
                    "Pi launch argument '--mode' is controlled by Ortres and cannot be overridden."
                        .to_string()
            }
        );
        assert!(matches!(
            resolve_pi_launch_args("--session old.jsonl"),
            PiLaunchArgsResolution::Err { .. }
        ));
        assert!(matches!(
            resolve_pi_launch_args("prompt pi immediately"),
            PiLaunchArgsResolution::Err { .. }
        ));
        assert!(matches!(
            resolve_pi_launch_args("--plan @instructions.md"),
            PiLaunchArgsResolution::Err { .. }
        ));
    }

    // TS: "rejects --provider without --model, which Pi 1.0 refuses at startup"
    #[test]
    fn rejects_provider_without_model() {
        let rejection = PiLaunchArgsResolution::Err {
            message: "Pi launch argument '--provider' requires '--model'.".to_string(),
        };
        assert_eq!(resolve_pi_launch_args("--provider openrouter"), rejection);
        assert_eq!(
            resolve_pi_launch_args("--provider=openrouter --models gpt-6"),
            rejection
        );
        assert!(matches!(
            resolve_pi_launch_args("--provider openrouter --model=deepseek/v4"),
            PiLaunchArgsResolution::Ok { .. }
        ));
        assert!(matches!(
            resolve_pi_launch_args("--model deepseek/v4"),
            PiLaunchArgsResolution::Ok { .. }
        ));
    }

    // TS: "materializePiT3McpExtension never exposes a torn extension file"
    // (injected-fs level: materialized content is the full source, never partial)
    #[test]
    fn materializes_full_extension_source_atomically() {
        let directory = tempfile::tempdir().expect("tempdir");
        let dest = materialize_pi_t3_mcp_extension(directory.path().to_string_lossy().as_ref())
            .expect("materialize");
        let contents = std::fs::read_to_string(&dest).expect("read back");
        assert_eq!(contents, pi_t3_mcp_extension_source_content());
        assert!(
            contents.contains("registerTools"),
            "completed template materialized"
        );
        // Re-materializing with a stale file restores the full source.
        std::fs::write(&dest, "partial").expect("corrupt");
        let dest2 =
            materialize_pi_t3_gateway_extension(directory.path().to_string_lossy().as_ref())
                .expect("gateway materialize");
        let gateway_contents = std::fs::read_to_string(&dest2).expect("gateway read");
        assert_eq!(gateway_contents, PI_T3_GATEWAY_EXTENSION_SOURCE);
        let dest3 = materialize_pi_t3_mcp_extension(directory.path().to_string_lossy().as_ref())
            .expect("re-materialize");
        assert_eq!(
            std::fs::read_to_string(&dest3).expect("read back 2"),
            pi_t3_mcp_extension_source_content()
        );
    }

    // A pi launch concurrent with the materialize reads the extension file from disk; a
    // truncate-then-write exposes an empty or partial file mid-write.
    #[test]
    fn never_exposes_a_torn_extension_file_to_a_concurrent_reader() {
        let directory = tempfile::tempdir().expect("tempdir");
        let cache_dir = directory.path().to_string_lossy().into_owned();
        let file = directory.path().join(PI_T3_MCP_EXTENSION_FILENAME);
        let length = pi_t3_mcp_extension_source_content().len();
        std::thread::scope(|scope| {
            let writer = scope.spawn(|| {
                for _ in 0..120 {
                    let _ = std::fs::remove_file(&file);
                    std::thread::scope(|pair| {
                        let other = pair.spawn(|| materialize_pi_t3_mcp_extension(&cache_dir));
                        materialize_pi_t3_mcp_extension(&cache_dir).expect("materialize");
                        other.join().expect("join").expect("materialize");
                    });
                }
            });
            while !writer.is_finished() {
                // Missing between writes is legitimate; a successful read must be whole.
                if let Ok(text) = std::fs::read_to_string(&file) {
                    assert_eq!(text.len(), length);
                }
            }
            writer.join().expect("writer");
        });
    }
}
