//! Port of `apps/server/src/provider/ClaudeProvider.ts` lines 308–619: the capabilities probe.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::io;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use ortres_provider::claude_catalog_effort::ClaudeEffortCapSource;
use ortres_provider::claude_launch::{
    ClaudeLaunch, ClaudeQueryOptions, ClaudeSettingsOption, build_claude_launch,
};
use ortres_provider::claude_model_catalog::{CLAUDE_EFFORT_LEVELS, ClaudeModelInfo};
use ortres_provider::claude_process::ClaudeProcessError;
use ortres_provider::claude_session::{
    ClaudeExitReport, ClaudeInbound, ClaudeSession, ClaudeTransport, TransportFuture,
};
use ortres_provider::provider_core::server_snapshot_probe::{Sleep, timeout_option};
use ortres_provider::server_status::resolve_provider_probe_timeout_ms;
use ortres_shared::js_text::js_trim;
use ortres_shared::shell::SpawnExecutableResolution;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use super::{
    CAPABILITIES_PROBE_TIMEOUT_MS, ClaudeCapabilitiesProbeInput,
    ClaudeCapabilitiesProbeQueryOptions, ClaudeProbeSpawnVia,
    build_claude_capabilities_probe_query_options,
};
use crate::provider::claude_usage_limits::ClaudeUsageResponse;
use crate::provider::drivers::claude_executable::{
    ClaudeExecutableFileCheck, is_existing_file, resolve_claude_sdk_executable_path,
};
use crate::provider::drivers::claude_home::{
    ClaudeSettings, ClaudeSettingsEnv, has_claude_managed_mcp_config, make_claude_environment,
    read_claude_settings_env,
};

/// `DEFAULT_TIMEOUT_MS` of `snapshotProbe.ts`.
const OPTIONAL_REQUEST_TIMEOUT_MS: u64 = 4_000;

/// `nonEmptyProbeString`.
pub fn non_empty_probe_string(value: &str) -> Option<&str> {
    Some(js_trim(value)).filter(|candidate| !candidate.is_empty())
}

/// The `ClaudeSettings` fields this provider reads.
#[derive(Debug, Clone)]
pub struct ClaudeProviderSettings {
    pub enabled: bool,
    pub custom_models: Value,
    pub launch_args: Option<String>,
    pub home: ClaudeSettings,
}

/// `ClaudeCapabilitiesProbe`.
#[derive(Debug, Clone, Default)]
pub struct ClaudeCapabilitiesProbe {
    pub email: Option<String>,
    pub workspace_id: Option<String>,
    pub subscription_type: Option<String>,
    pub token_source: Option<String>,
    pub api_key_source: Option<String>,
    /// OAuth applies only to firstParty; Bedrock uses external AWS credentials and omits
    /// subscription/token fields.
    pub api_provider: Option<String>,
    pub slash_commands: Vec<Value>,
    pub models: Option<Vec<ClaudeModelInfo>>,
    /// `None` means get_usage failed; absent windows on success mean no subscription windows.
    pub usage: Option<ClaudeUsageResponse>,
    pub usage_checked_at: Option<String>,
    /// Each settings source's `maxEffortLevel` caps; Claude Code clamps every higher effort.
    pub effort_cap_sources: Option<Vec<ClaudeEffortCapSource>>,
}

/// `parseClaudeMaxEffortLevel`.
fn parse_claude_max_effort_level(value: Option<&Value>) -> Option<String> {
    let value = value?.as_str()?;
    CLAUDE_EFFORT_LEVELS
        .contains(&value)
        .then(|| value.to_owned())
}

/// `parseClaudeModelMaxEffortLevels`.
fn parse_claude_model_max_effort_levels(
    model_settings: Option<&Value>,
) -> Option<Vec<(String, String)>> {
    let levels: Vec<(String, String)> = model_settings?
        .as_object()?
        .iter()
        .filter_map(|(model, settings)| {
            let level = parse_claude_max_effort_level(settings.get("maxEffortLevel"))?;
            Some((model.clone(), level))
        })
        .collect();
    (!levels.is_empty()).then_some(levels)
}

/// `parseClaudeEffortCapSource`.
fn parse_claude_effort_cap_source(settings: Option<&Value>) -> Option<ClaudeEffortCapSource> {
    let settings = settings?;
    let max_effort_level = parse_claude_max_effort_level(settings.get("maxEffortLevel"));
    let model_max_effort_levels =
        parse_claude_model_max_effort_levels(settings.get("modelSettings"));
    (max_effort_level.is_some() || model_max_effort_levels.is_some()).then_some(
        ClaudeEffortCapSource {
            max_effort_level,
            model_max_effort_levels,
        },
    )
}

/// `parseClaudeEffortCapSources`: `sources` holds each settings file's raw settings. CLIs that
/// report only the merged `effective` settings are read as a single source.
pub fn parse_claude_effort_cap_sources(
    settings: Option<&Value>,
) -> Option<Vec<ClaudeEffortCapSource>> {
    let sources: Vec<ClaudeEffortCapSource> = match settings
        .and_then(|settings| settings.get("sources"))
        .and_then(Value::as_array)
    {
        Some(sources) => sources
            .iter()
            .filter_map(|source| parse_claude_effort_cap_source(source.get("settings")))
            .collect(),
        None => {
            parse_claude_effort_cap_source(settings.and_then(|settings| settings.get("effective")))
                .into_iter()
                .collect()
        }
    };
    (!sources.is_empty()).then_some(sources)
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `parseClaudeInitializationCommands`.
pub fn parse_claude_initialization_commands(commands: Option<&Value>) -> Vec<Value> {
    let commands = commands
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|command| {
            let name = non_empty_probe_string(text(command, "name")?)?;
            let mut parsed = Map::new();
            parsed.insert("name".to_owned(), json!(name));
            if let Some(description) = text(command, "description").and_then(non_empty_probe_string)
            {
                parsed.insert("description".to_owned(), json!(description));
            }
            if let Some(hint) = text(command, "argumentHint").and_then(non_empty_probe_string) {
                parsed.insert("input".to_owned(), json!({ "hint": hint }));
            }
            Some(Value::Object(parsed))
        })
        .collect();
    dedupe_slash_commands(commands)
}

fn has_description(command: &Map<String, Value>) -> bool {
    command
        .get("description")
        .and_then(Value::as_str)
        .is_some_and(|description| !description.is_empty())
}

fn hint(command: &Map<String, Value>) -> Option<&str> {
    command
        .get("input")
        .and_then(|input| text(input, "hint"))
        .filter(|hint| !hint.is_empty())
}

/// `dedupeSlashCommands`.
pub fn dedupe_slash_commands(commands: Vec<Value>) -> Vec<Value> {
    let mut deduped: Vec<Map<String, Value>> = Vec::new();
    let mut positions: HashMap<String, usize> = HashMap::new();
    for command in commands {
        let Value::Object(mut command) = command else {
            continue;
        };
        let Some(name) = command
            .get("name")
            .and_then(Value::as_str)
            .and_then(non_empty_probe_string)
            .map(str::to_owned)
        else {
            continue;
        };
        let key = name.to_lowercase();
        let Some(existing) = positions
            .get(&key)
            .and_then(|position| deduped.get_mut(*position))
        else {
            command.insert("name".to_owned(), Value::String(name));
            positions.insert(key, deduped.len());
            deduped.push(command);
            continue;
        };
        if !has_description(existing)
            && has_description(&command)
            && let Some(description) = command.get("description")
        {
            existing.insert("description".to_owned(), description.clone());
        }
        if hint(existing).is_none()
            && let Some(hint) = hint(&command)
        {
            existing.insert("input".to_owned(), json!({ "hint": hint }));
        }
    }
    deduped.into_iter().map(Value::Object).collect()
}

fn js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// `claudeGatewayDiscoveryGraceMs`: with gateway model discovery on, Claude Code refreshes its
/// model cache in the background after initialization, so the probe subprocess outlives init by
/// Claude Code's discovery timeout. `environment` is the process environment with the settings
/// `env` block over it.
pub fn claude_gateway_discovery_grace_ms(
    environment: &[(String, String)],
    settings_env: &ClaudeSettingsEnv,
) -> f64 {
    let variable = |name: &str| {
        environment
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
    };
    let enabled = settings_env
        .claude_code_enable_gateway_model_discovery
        .as_ref()
        .map(js_string)
        .or_else(|| variable("CLAUDE_CODE_ENABLE_GATEWAY_MODEL_DISCOVERY"))
        .unwrap_or_default();
    let enabled = js_trim(&enabled).to_lowercase();
    if enabled.is_empty() || enabled == "0" || enabled == "false" {
        return 0.0;
    }
    let base_url = settings_env
        .anthropic_base_url
        .clone()
        .or_else(|| variable("ANTHROPIC_BASE_URL"))
        .unwrap_or_default();
    if js_trim(&base_url).is_empty() {
        return 0.0;
    }
    let configured = settings_env
        .claude_code_gateway_model_discovery_timeout_ms
        .as_ref()
        .map(js_string)
        .or_else(|| variable("CLAUDE_CODE_GATEWAY_MODEL_DISCOVERY_TIMEOUT_MS"))
        .and_then(|value| js_trim(&value).parse::<f64>().ok());
    match configured {
        Some(timeout) if timeout.is_finite() && timeout > 0.0 => timeout,
        _ => 3_000.0,
    }
}

/// `ClaudeCapabilitiesProbeSdkError`. Usage and settings failures are dropped where they
/// happen, so only initialization raises it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeCapabilitiesProbeSdkError {
    pub operation: &'static str,
    pub cause: String,
}

impl fmt::Display for ClaudeCapabilitiesProbeSdkError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "Claude capability probe {} failed.",
            self.operation
        )
    }
}

impl std::error::Error for ClaudeCapabilitiesProbeSdkError {}

/// The CLI of one probe. Dropping it is the SDK's abort: the child is killed.
pub struct ClaudeProbeChild {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
}

impl ClaudeProbeChild {
    fn new(mut child: Child) -> io::Result<Self> {
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| io::Error::other("the Claude probe has no stdout pipe"))?;
        Ok(Self {
            stdin: child.stdin.take(),
            stdout: BufReader::new(stdout),
            child,
        })
    }
}

impl ClaudeTransport for ClaudeProbeChild {
    fn write_line<'a>(&'a mut self, line: &'a str) -> TransportFuture<'a, ()> {
        Box::pin(async move {
            let stdin = self.stdin.as_mut().ok_or(ClaudeProcessError::StdinClosed)?;
            stdin
                .write_all(format!("{line}\n").as_bytes())
                .await
                .map_err(ClaudeProcessError::Io)?;
            stdin.flush().await.map_err(ClaudeProcessError::Io)
        })
    }

    fn next_line(&mut self) -> TransportFuture<'_, Option<String>> {
        Box::pin(async move {
            let mut line = Vec::new();
            let read = self
                .stdout
                .read_until(b'\n', &mut line)
                .await
                .map_err(ClaudeProcessError::Io)?;
            if read == 0 {
                return Ok(None);
            }
            if line.last() == Some(&b'\n') {
                line.pop();
            }
            Ok(Some(String::from_utf8_lossy(&line).into_owned()))
        })
    }

    fn exit_report(&mut self) -> TransportFuture<'_, ClaudeExitReport> {
        Box::pin(async move {
            let status = self
                .child
                .wait()
                .await
                .map_err(|error| ClaudeProcessError::Wait(error.to_string()))?;
            Ok(ClaudeExitReport::from_status(Some(status), String::new()))
        })
    }
}

/// The SDK's spawn of the probe CLI, through the probe's own hook when it has one.
pub async fn connect_claude_probe(
    launch: ClaudeLaunch,
    spawn_via: Option<ClaudeProbeSpawnVia>,
) -> io::Result<ClaudeProbeChild> {
    let options = ortres_provider::claude_process::ClaudeSpawnOptions {
        command: launch.command,
        args: launch.args,
        cwd: launch.cwd.map(Into::into),
        env: launch.env,
        agent_scope: false,
    };
    let child = match spawn_via {
        Some(spawn_via) => spawn_via.spawn(options).await?,
        None => {
            let mut command = Command::new(&options.command);
            command
                .args(&options.args)
                .env_clear()
                .envs(options.env.iter().map(|(name, value)| (name, value)))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            if let Some(cwd) = &options.cwd {
                command.current_dir(cwd);
            }
            command.spawn()?
        }
    };
    ClaudeProbeChild::new(child)
}

/// The host facts and clock of one probe.
#[derive(Clone)]
pub struct ClaudeProbeHost {
    pub platform: String,
    pub home: String,
    /// Read on Linux only.
    pub supports_env_chdir: bool,
    pub managed_mcp_config: bool,
    pub sleep: Sleep,
    pub now_iso: Arc<dyn Fn() -> String + Send + Sync>,
}

impl ClaudeProbeHost {
    pub async fn live() -> Self {
        let platform = ortres_shared::host_process::platform().to_owned();
        let supports_env_chdir = platform == "linux"
            && tokio::task::spawn_blocking(ortres_shared::env_trampoline::supports_env_chdir)
                .await
                .unwrap_or(false);
        Self {
            supports_env_chdir,
            managed_mcp_config: has_claude_managed_mcp_config(),
            platform,
            home: ortres_shared::host_process::home_directory(),
            sleep: Arc::new(|duration| tokio::time::sleep(duration).boxed()),
            now_iso: Arc::new(crate::provider::unavailable_provider_snapshot::now_iso),
        }
    }

    fn spawn_via(&self) -> Option<ClaudeProbeSpawnVia> {
        match self.platform.as_str() {
            "win32" => Some(ClaudeProbeSpawnVia::LauncherThread),
            "linux" if self.supports_env_chdir => Some(ClaudeProbeSpawnVia::Env),
            _ => None,
        }
    }
}

pub(super) fn environment_map(environment: &[(String, String)]) -> HashMap<String, String> {
    environment.iter().cloned().collect()
}

/// The `query()` options as this port's SDK launch reads them.
fn claude_probe_query(options: ClaudeCapabilitiesProbeQueryOptions) -> ClaudeQueryOptions {
    let mut extra_args = vec![(
        "setting-sources".to_owned(),
        Some(options.setting_sources.join(",")),
    )];
    if !options.persist_session {
        extra_args.push(("no-session-persistence".to_owned(), None));
    }
    if options.strict_mcp_config == Some(true) {
        extra_args.push(("strict-mcp-config".to_owned(), None));
    }
    // The probe registers no MCP server and allows no tool, so neither adds a flag.
    ClaudeQueryOptions {
        path_to_claude_code_executable: options.path_to_claude_code_executable,
        env: options.env.into_iter().collect(),
        cwd: options.cwd.map(|cwd| cwd.to_string_lossy().into_owned()),
        settings: options
            .settings
            .as_object()
            .cloned()
            .map(ClaudeSettingsOption::Inline),
        extra_args,
        ..ClaudeQueryOptions::default()
    }
}

fn request_fields(fields: Value) -> Map<String, Value> {
    fields.as_object().cloned().unwrap_or_default()
}

/// Sends `get_usage` and `get_settings` together and reads both answers under one deadline.
/// A failed or missing answer is `None`.
async fn read_usage_and_settings<T: ClaudeTransport>(
    session: &mut ClaudeSession<T>,
    sleep: &Sleep,
) -> (Option<Value>, Option<Value>) {
    let mut usage = None;
    let mut settings = None;
    let read = async {
        // Only the rate limits are read, so skip the local transcript scan that fills
        // `behaviors`: with a few GB of transcripts it outlasts the deadline.
        let mut usage_id = session
            .send_control_request(request_fields(
                json!({ "subtype": "get_usage", "skip_behaviors": true }),
            ))
            .await
            .ok();
        let mut settings_id = session
            .send_control_request(request_fields(json!({ "subtype": "get_settings" })))
            .await
            .ok();
        while usage_id.is_some() || settings_id.is_some() {
            let Ok(Some(inbound)) = session.next().await else {
                break;
            };
            let ClaudeInbound::ControlResponse {
                request_id, result, ..
            } = inbound
            else {
                continue;
            };
            if usage_id.as_ref() == Some(&request_id) {
                usage_id = None;
                usage = result.ok();
            } else if settings_id.as_ref() == Some(&request_id) {
                settings_id = None;
                settings = result.ok();
            }
        }
    };
    timeout_option(sleep, OPTIONAL_REQUEST_TIMEOUT_MS, read).await;
    (usage, settings)
}

/// `probeClaudeCapabilities`. It sends no prompt, so initialization stays local IPC and no
/// request reaches Anthropic. Dropping the returned future kills the CLI.
pub async fn probe_claude_capabilities<T, C, F>(
    host: &ClaudeProbeHost,
    settings: &ClaudeProviderSettings,
    environment: &[(String, String)],
    cwd: Option<&str>,
    include_status: bool,
    connect: C,
) -> Result<
    ClaudeCapabilitiesProbe,
    super::claude_capabilities_probe_error::ClaudeCapabilitiesProbeError,
>
where
    T: ClaudeTransport + 'static,
    C: FnOnce(ClaudeLaunch, Option<ClaudeProbeSpawnVia>) -> F,
    F: Future<Output = io::Result<T>>,
{
    let result = run_probe(host, settings, environment, cwd, include_status, connect).await;
    if let Err(error) = &result {
        tracing::warn!(errorTag = error.tag(), "Claude capability probe failed.");
    }
    result
}

async fn run_probe<T, C, F>(
    host: &ClaudeProbeHost,
    settings: &ClaudeProviderSettings,
    environment: &[(String, String)],
    cwd: Option<&str>,
    include_status: bool,
    connect: C,
) -> Result<
    ClaudeCapabilitiesProbe,
    super::claude_capabilities_probe_error::ClaudeCapabilitiesProbeError,
>
where
    T: ClaudeTransport + 'static,
    C: FnOnce(ClaudeLaunch, Option<ClaudeProbeSpawnVia>) -> F,
    F: Future<Output = io::Result<T>>,
{
    use super::claude_capabilities_probe_error::ClaudeCapabilitiesProbeError;

    let initialize = async {
        let claude_environment = make_claude_environment(&settings.home, environment);
        let is_file: ClaudeExecutableFileCheck = Box::new(is_existing_file);
        let executable_path = resolve_claude_sdk_executable_path(
            &settings.home.binary_path,
            &environment_map(&claude_environment),
            &host.platform,
            SpawnExecutableResolution::default_value(),
            &is_file,
        );
        // Workspace probes (no usage) discard models; the machine probe refreshes the shared
        // cache.
        let grace_ms = if include_status {
            claude_gateway_discovery_grace_ms(
                &claude_environment,
                &read_claude_settings_env(&settings.home, cwd, &claude_environment),
            )
        } else {
            0.0
        };
        let spawn_via = host.spawn_via();
        let options = build_claude_capabilities_probe_query_options(ClaudeCapabilitiesProbeInput {
            executable_path,
            environment: environment_map(&claude_environment),
            cwd: cwd.map(str::to_owned),
            managed_mcp_config: host.managed_mcp_config,
            spawn_via,
        });
        let failed = |cause: String| {
            ClaudeCapabilitiesProbeError::Sdk(ClaudeCapabilitiesProbeSdkError {
                operation: "initialize",
                cause,
            })
        };
        let query = claude_probe_query(options);
        let launch = build_claude_launch(&query)
            .and_then(|launch| launch.with_its_node(&query.path_to_claude_code_executable))
            .map_err(|error| failed(error.to_string()))?;
        let fields = launch.initialize_fields.clone();
        let transport = connect(launch, spawn_via)
            .await
            .map_err(|error| failed(error.to_string()))?;
        let mut session = ClaudeSession::new(transport);
        let init = session
            .initialize(fields)
            .await
            .map_err(|error| failed(error.to_string()))?;
        Ok::<_, ClaudeCapabilitiesProbeError>((session, init, grace_ms))
    };
    let timeout_ms = resolve_provider_probe_timeout_ms(
        "claude",
        CAPABILITIES_PROBE_TIMEOUT_MS,
        &environment_map(environment),
    );
    let (mut session, init, grace_ms) = timeout_option(&host.sleep, timeout_ms, initialize)
        .await
        .ok_or(ClaudeCapabilitiesProbeError::Timeout)??;

    // Usage has its own deadline so a slow optional request cannot discard initialization.
    // Workspace probes skip both requests.
    let usage_checked_at = (host.now_iso)();
    let (usage, settings_response) = if include_status {
        read_usage_and_settings(&mut session, &host.sleep).await
    } else {
        (None, None)
    };
    let usage = usage.map(|response| ClaudeUsageResponse {
        rate_limits_available: response
            .get("rate_limits_available")
            .and_then(Value::as_bool),
        rate_limits: response.get("rate_limits").cloned(),
    });
    let account = init.get("account");
    let field = |name: &str| {
        account
            .and_then(|account| text(account, name))
            .map(str::to_owned)
    };
    let models = init
        .get("models")
        .and_then(Value::as_array)
        .map(|models| {
            models
                .iter()
                .filter_map(|model| serde_json::from_value(model.clone()).ok())
                .collect::<Vec<ClaudeModelInfo>>()
        })
        .filter(|models| !models.is_empty());
    let probe = ClaudeCapabilitiesProbe {
        email: field("email"),
        workspace_id: None,
        subscription_type: field("subscriptionType"),
        token_source: field("tokenSource"),
        api_key_source: field("apiKeySource"),
        api_provider: field("apiProvider"),
        slash_commands: parse_claude_initialization_commands(init.get("commands")),
        models,
        usage_checked_at: usage.is_some().then_some(usage_checked_at),
        usage,
        effort_cap_sources: parse_claude_effort_cap_sources(settings_response.as_ref()),
    };

    if grace_ms > 0.0 {
        let grace = Duration::try_from_secs_f64(grace_ms / 1_000.0).unwrap_or(Duration::MAX);
        let sleep = (host.sleep)(grace);
        // Reads on, so a CLI that is still writing does not block on a full pipe.
        tokio::spawn(async move {
            let drain = async { while let Ok(Some(_)) = session.next().await {} };
            tokio::select! {
                () = sleep => {}
                () = drain => {}
            }
        });
    }
    Ok(probe)
}
