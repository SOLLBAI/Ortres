#![allow(clippy::type_complexity)]

//! Port of `apps/server/src/provider/providerMaintenanceRunner.ts` lines 1–450: the installer
//! command, its progress lines and the services of the runner. `ok.rs` holds `updateProvider`.

pub mod node;
pub mod ok;
#[cfg(test)]
mod runner_tests;

use std::collections::HashMap;
use std::convert::Infallible;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::Duration;

use futures::future::{BoxFuture, join_all, try_join_all};
use futures::stream::BoxStream;
use futures::{FutureExt as _, StreamExt as _};
use ortres_provider::codex_stderr::strip_vt_control_characters;
use ortres_provider::provider_core::server_collect_stream_text::{
    CollectUint8StreamTextInput, CollectedUint8StreamText, collect_uint8_stream_text,
};
use ortres_provider::provider_core::server_maintenance::ProviderMaintenanceCapabilities;
use ortres_provider::provider_core::server_maintenance_resolver::ProviderMaintenanceCommandAction;
use ortres_provider::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::ResolvedMaintenance;
use ortres_provider::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::{
    RegistryClient, enrich_provider_snapshot_with_version_advisory,
};
use ortres_provider::provider_core::server_provider_latest_versions::ProviderLatestVersions;
use ortres_shared::host_process;
use ortres_shared::js_text::{is_js_space, js_trim};
use ortres_shared::shell::ResolvedSpawnCommand;
use ortres_shared::shell::resolve_command_path::{SpawnCommandOptions, resolve_spawn_command};
use ortres_types::server::{
    ServerProvider, ServerProviderUpdateState, ServerProviderUpdateStateOutput,
    ServerProviderUpdateStateStatus, ServerProviderVersionAdvisoryStatus,
};
use regex::Regex;
use serde_json::Value;

use super::codex_installation::ProviderInstallState;
use super::provider_compatibility::CompatibilityAdvisory;
use super::provider_instance_registry::Scope;
use super::provider_maintenance_command_coordinator::ProviderMaintenanceCommandCoordinator;
use super::provider_registry::SetMaintenanceActionStateInput;
use super::unavailable_provider_snapshot::now_iso;
use crate::process::node_child_process_spawner::{NodeChildProcessSpawner, StdioOption};
use crate::process_runner::ChildProcessSpawner;
use crate::provider_installation_gate::UpdateGate;
use crate::settings_plain::utf16_len;

const UPDATE_OUTPUT_MAX_BYTES: usize = 10_000;
/// Sample installer output because every progress update resends the provider list to all clients.
const UPDATE_PROGRESS_INTERVAL: Duration = Duration::from_secs(1);
const UPDATE_PROGRESS_MAX_LENGTH: usize = 200;
/// An installer may write for minutes without a line ending; only its tail matters.
const UPDATE_PARTIAL_LINE_MAX_LENGTH: usize = 4_096;
/// The default of `ChildProcess`' `forceKillAfter` never applies here: nothing times the command
/// out, so only a server shutdown ends it.
const FORCE_KILL_AFTER_MS: u64 = 1_000;

/// `ProviderMaintenanceCommandResult`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderMaintenanceCommandResult {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: Option<i32>,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

/// The target of `updateProvider`. A bare driver kind updates its default instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateProviderTarget {
    pub provider: String,
    pub instance_id: Option<String>,
    pub target_version: Option<String>,
}

impl From<&str> for UpdateProviderTarget {
    fn from(provider: &str) -> Self {
        Self {
            provider: provider.to_owned(),
            instance_id: None,
            target_version: None,
        }
    }
}

/// `ServerProviderUpdatedPayload`.
#[derive(Debug, Clone)]
pub struct ServerProviderUpdatedPayload {
    pub providers: Vec<ServerProvider>,
}

/// `ServerProviderUpdateError`; `isServerProviderUpdateError` is this type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerProviderUpdateError {
    pub provider: String,
    pub reason: String,
}

impl std::fmt::Display for ServerProviderUpdateError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "Provider update failed for {}: {}",
            self.provider, self.reason
        )
    }
}

impl std::error::Error for ServerProviderUpdateError {}

/// `resolveSpawnCommand`.
pub type ResolveSpawnCommand =
    Arc<dyn Fn(&str, &[String], &SpawnCommandOptions) -> ResolvedSpawnCommand + Send + Sync>;

/// Node, which has the provider registry, did not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RegistryLost;

const REGISTRY_LOST: &str = "Could not read the providers of this server. Try again.";

pub type Asked<'a, T> = BoxFuture<'a, Result<T, RegistryLost>>;

/// What the runner needs of `ProviderRegistry`, and of the state behind it.
pub trait UpdateRegistry: Send + Sync {
    fn get_providers(&self) -> Asked<'_, Vec<ServerProvider>>;
    fn refresh_instance<'a>(&'a self, instance_id: &'a str) -> Asked<'a, Vec<ServerProvider>>;
    fn refresh_after_update<'a>(
        &'a self,
        provider: &'a str,
        selected_instance_id: &'a str,
    ) -> Asked<'a, Vec<ServerProvider>>;
    fn maintenance_capabilities<'a>(
        &'a self,
        instance_id: &'a str,
        provider: &'a str,
        fresh: bool,
    ) -> Asked<'a, ProviderMaintenanceCapabilities>;
    /// Forgets the latest version the registry found with the last fresh capabilities.
    fn invalidate_latest_version<'a>(&'a self, instance_id: &'a str) -> Asked<'a, ()>;
    /// `providerCompatibility` of the current model manifest.
    fn compatibility<'a>(
        &'a self,
        provider: &'a str,
        version: Option<&'a str>,
    ) -> Asked<'a, Option<CompatibilityAdvisory>>;
    /// The providers are complete only for the state an update ends with.
    fn set_action_state(
        &self,
        input: SetMaintenanceActionStateInput,
    ) -> Asked<'_, Vec<ServerProvider>>;
}

/// The managed Antigravity runtime. The errors are for the user.
pub trait AntigravityUpdates: Send + Sync {
    fn start<'a>(
        &'a self,
        instance_id: &'a str,
    ) -> BoxFuture<'a, Result<ProviderInstallState, String>>;
    /// The current state and every later one.
    fn changes(
        &self,
        instance_id: &str,
    ) -> BoxStream<'static, Result<ProviderInstallState, String>>;
}

/// What `ProviderMaintenanceRunner.make` reads from its context.
pub struct ProviderMaintenanceRunnerServices {
    pub provider_registry: Arc<dyn UpdateRegistry>,
    /// Must give the child no stdin, as [`update_command_spawner`] does.
    pub spawner: Arc<dyn ChildProcessSpawner>,
    pub resolve_spawn_command: ResolveSpawnCommand,
    pub http_client: Arc<dyn RegistryClient>,
    pub latest_versions: Arc<ProviderLatestVersions>,
    pub installation_gate: Arc<dyn UpdateGate>,
    pub antigravity_installation: Option<Arc<dyn AntigravityUpdates>>,
    /// The runner's own scope: closing it stops the updates still running.
    pub scope: Scope,
}

/// `ProviderMaintenanceRunner`.
pub struct ProviderMaintenanceRunner {
    services: ProviderMaintenanceRunnerServices,
    command_coordinator: ProviderMaintenanceCommandCoordinator<ServerProviderUpdateError>,
}

/// The production spawner. Nothing answers an update command, so one that reads stdin must see
/// EOF, not wait.
pub fn update_command_spawner() -> NodeChildProcessSpawner {
    NodeChildProcessSpawner {
        stdin: StdioOption::Ignore,
        ..NodeChildProcessSpawner::default()
    }
}

/// The production [`ResolveSpawnCommand`].
pub fn host_resolve_spawn_command() -> ResolveSpawnCommand {
    Arc::new(resolve_spawn_command)
}

/// `ProviderMaintenanceCommandError`.
#[derive(Debug, Clone, PartialEq)]
struct ProviderMaintenanceCommandError {
    message: String,
}

impl ProviderMaintenanceCommandError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl From<RegistryLost> for ProviderMaintenanceCommandError {
    fn from(_: RegistryLost) -> Self {
        Self::new(REGISTRY_LOST)
    }
}

struct VerifiedProviderRefresh {
    verified_providers: Vec<ServerProvider>,
    advisory_enriched: bool,
}

const OPENCODE_SERVER_RESTART_MESSAGE: &str =
    "OpenCode CLI updated. Restart the configured local OpenCode server to use the new version.";

fn needs_open_code_server_restart(providers: &[ServerProvider]) -> bool {
    providers.iter().any(|provider| {
        provider.driver == "opencode"
            && match (&provider.installed_version, &provider.version) {
                (Some(Some(installed)), Some(version)) => installed != version,
                _ => false,
            }
    })
}

fn error_message(cause: &Value) -> Option<&str> {
    cause.get("message").and_then(Value::as_str)
}

/// `env` and `extendEnv` of the child. The names in `unset_env` are the ones TypeScript sets to
/// `undefined`, which the child must not inherit.
fn child_environment(
    update: &ProviderMaintenanceCommandAction,
) -> (Option<HashMap<String, String>>, bool) {
    if update.unset_env.is_empty() {
        return (update.env.clone(), true);
    }
    let removed = |name: &str| {
        update.unset_env.iter().any(|unset| {
            if cfg!(windows) {
                unset.eq_ignore_ascii_case(name)
            } else {
                unset == name
            }
        })
    };
    let mut environment: HashMap<String, String> = host_process::environment()
        .into_iter()
        .filter(|(name, _)| !removed(name))
        .filter_map(|(name, value)| Some((name, value?)))
        .collect();
    environment.extend(update.env.clone().unwrap_or_default());
    (Some(environment), false)
}

/// `TextDecoder.decode(chunk, { stream: true })`: keeps a character cut between two chunks.
#[derive(Default)]
struct TextDecoder {
    pending: Vec<u8>,
}

impl TextDecoder {
    fn decode(&mut self, chunk: &[u8]) -> String {
        self.pending.extend_from_slice(chunk);
        let mut end = self.pending.len();
        let last = self.pending.utf8_chunks().last();
        if let Some(invalid) = last.map(|last| last.invalid())
            && std::str::from_utf8(invalid).is_err_and(|error| error.error_len().is_none())
        {
            end -= invalid.len();
        }
        let rest = self.pending.split_off(end);
        let complete = std::mem::replace(&mut self.pending, rest);
        String::from_utf8_lossy(&complete).into_owned()
    }
}

/// `trackProgress` and the collection of one output stream.
async fn collect_output(
    stream: BoxStream<'static, Result<Vec<u8>, Value>>,
    pending_progress: &Mutex<Option<String>>,
) -> Result<CollectedUint8StreamText, Value> {
    let mut decoder = TextDecoder::default();
    let mut partial_line = String::new();
    let mut failure = None;
    let chunks = stream.scan((), |(), chunk| {
        std::future::ready(match chunk {
            Ok(chunk) => {
                let split = split_output_lines(&partial_line, &decoder.decode(&chunk));
                partial_line = split.partial_line;
                let line = to_progress_line(&partial_line).or_else(|| {
                    split
                        .lines
                        .iter()
                        .rev()
                        .find_map(|line| to_progress_line(line))
                });
                if line.is_some() {
                    *pending_progress
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = line;
                }
                Some(chunk)
            }
            Err(error) => {
                failure = Some(error);
                None
            }
        })
    });
    let collected = collect_uint8_stream_text(CollectUint8StreamTextInput {
        stream: chunks,
        max_bytes: Some(UPDATE_OUTPUT_MAX_BYTES),
        truncated_marker: None,
    })
    .await;
    match failure {
        Some(error) => Err(error),
        None => Ok(collected),
    }
}

/// Hands on the newest progress line, at most one per interval, until dropped.
async fn report_progress(
    pending_progress: &Mutex<Option<String>>,
    on_progress: &(dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync),
) -> Infallible {
    loop {
        let line = pending_progress
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(line) = line {
            on_progress(line).await;
        }
        tokio::time::sleep(UPDATE_PROGRESS_INTERVAL).await;
    }
}

/// `runProviderMaintenanceCommandWithSpawner`.
///
/// No timeout: killing an installer mid-install leaves the provider half-replaced (npm has moved
/// the old package and its shims aside; `claude update` leaves a truncated binary), and an
/// installer still running must keep the update's locks until it exits.
async fn run_provider_maintenance_command_with_spawner(
    services: &ProviderMaintenanceRunnerServices,
    update: &ProviderMaintenanceCommandAction,
    on_progress: &(dyn Fn(String) -> BoxFuture<'static, ()> + Send + Sync),
) -> Result<ProviderMaintenanceCommandResult, ProviderMaintenanceCommandError> {
    let (env, extend_env) = child_environment(update);
    // Windows batch shims require shell dispatch through resolveSpawnCommand.
    let resolved = (services.resolve_spawn_command)(
        &update.executable,
        &update.args,
        &SpawnCommandOptions {
            extend_env: env.is_some().then_some(extend_env),
            env: env.clone(),
            bypass_npm_shim: None,
        },
    );
    // Dropping the child ends it.
    let child = services
        .spawner
        .spawn(
            resolved.command,
            resolved.args,
            None,
            env,
            extend_env,
            resolved.shell,
            FORCE_KILL_AFTER_MS,
        )
        .await
        .map_err(|cause| {
            ProviderMaintenanceCommandError::new(format!(
                "Failed to run update command {}: {}",
                update.executable,
                error_message(&cause).unwrap_or_default()
            ))
        })?;
    let pending_progress = Mutex::new(None);
    let work = async {
        tokio::try_join!(
            collect_output(child.stdout(), &pending_progress),
            collect_output(child.stderr(), &pending_progress),
            child.exit_code(),
        )
    };
    let finished = tokio::select! {
        biased;
        finished = work => finished,
        never = report_progress(&pending_progress, on_progress) => match never {},
    };
    let (stdout, stderr, exit_code) = finished.map_err(|cause| {
        let message = error_message(&cause).unwrap_or("Update command failed to run.");
        ProviderMaintenanceCommandError::new(message)
    })?;
    Ok(ProviderMaintenanceCommandResult {
        stdout: stdout.text,
        stderr: stderr.text,
        exit_code: Some(exit_code),
        stdout_truncated: stdout.truncated,
        stderr_truncated: stderr.truncated,
    })
}

/// What `splitOutputLines` returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitOutputLines {
    pub lines: Vec<String>,
    pub partial_line: String,
}

static CURSOR_TO_LINE_START: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\x1b\[(?:0*1?G|999D)").ok());
static LINE_ENDING: LazyLock<Option<Regex>> = LazyLock::new(|| Regex::new(r"\r\n|\r|\n").ok());
static INCOMPLETE_ESCAPE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"\x1b(?:\[[0-9]*)?$").ok());

/// `split(/\r\n|\r|\n/)`.
fn split_lines(text: &str) -> Vec<&str> {
    match LINE_ENDING.as_ref() {
        Some(ending) => ending.split(text).collect(),
        None => vec![text],
    }
}

/// `text.slice(-units)`, never through the middle of a character.
fn last_units(text: &str, units: usize) -> &str {
    let mut length = 0;
    let mut start = text.len();
    for (index, character) in text.char_indices().rev() {
        length += character.len_utf16();
        if length > units {
            break;
        }
        start = index;
    }
    &text[start..]
}

/// `text.slice(0, units)`, never through the middle of a character.
fn first_units(text: &str, units: usize) -> &str {
    let mut length = 0;
    for (index, character) in text.char_indices() {
        length += character.len_utf16();
        if length > units {
            return &text[..index];
        }
    }
    text
}

/// `splitOutputLines`.
pub fn split_output_lines(partial_line: &str, text: &str) -> SplitOutputLines {
    let joined = format!("{partial_line}{text}");
    let joined = match CURSOR_TO_LINE_START.as_ref() {
        Some(redraw) => redraw.replace_all(&joined, "\r"),
        None => joined.as_str().into(),
    };
    let mut parts = split_lines(&joined);
    let partial_line = parts.pop().unwrap_or_default();
    SplitOutputLines {
        partial_line: last_units(partial_line, UPDATE_PARTIAL_LINE_MAX_LENGTH).to_owned(),
        lines: parts.into_iter().map(str::to_owned).collect(),
    }
}

/// `toProgressLine`.
pub fn to_progress_line(line: &str) -> Option<String> {
    if INCOMPLETE_ESCAPE
        .as_ref()
        .is_some_and(|incomplete| incomplete.is_match(line))
    {
        return None;
    }
    let text = strip_vt_control_characters(line)
        .split(is_js_space)
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if text.is_empty() {
        return None;
    }
    Some(if utf16_len(&text) <= UPDATE_PROGRESS_MAX_LENGTH {
        text
    } else {
        format!("{}…", first_units(&text, UPDATE_PROGRESS_MAX_LENGTH - 1))
    })
}

fn describe_command(command: &ProviderMaintenanceCommandAction) -> String {
    let executable = command
        .executable
        .rsplit(['\\', '/'])
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or(&command.executable);
    std::iter::once(executable)
        .chain(command.args.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ")
}

fn trim_nullable(value: &str) -> Option<&str> {
    Some(js_trim(value)).filter(|trimmed| !trimmed.is_empty())
}

fn command_output(result: &ProviderMaintenanceCommandResult) -> Option<String> {
    let output = [result.stderr.as_str(), result.stdout.as_str()]
        .into_iter()
        .filter(|output| !output.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    trim_nullable(&output).map(|output| first_units(output, UPDATE_OUTPUT_MAX_BYTES).to_owned())
}

/// Updaters report on stderr, but may follow their error with hints (`claude update` ends with
/// "Try running claude doctor"), so prefer the last line naming an error.
fn failure_reason(result: &ProviderMaintenanceCommandResult) -> Option<String> {
    let streams = [&result.stderr, &result.stdout].map(|output| {
        split_lines(output)
            .into_iter()
            .filter_map(to_progress_line)
            .collect::<Vec<_>>()
    });
    let names_an_error = |line: &&String| {
        let line = line.to_ascii_lowercase();
        line.contains("error") || line.contains("fail")
    };
    streams
        .iter()
        .find_map(|lines| lines.iter().rfind(names_an_error))
        .or_else(|| streams.iter().find_map(|lines| lines.last()))
        .cloned()
}

fn failure_message(result: &ProviderMaintenanceCommandResult) -> String {
    let summary = match result.exit_code {
        Some(exit_code) if exit_code != 0 => {
            format!("Update command exited with code {exit_code}")
        }
        _ => "Update command failed".to_owned(),
    };
    match failure_reason(result) {
        Some(reason) => format!("{summary}: {reason}"),
        None => format!("{summary}."),
    }
}

fn is_outdated_provider(provider: &ServerProvider) -> bool {
    provider.version_advisory.as_ref().is_some_and(|advisory| {
        matches!(
            advisory.status,
            ServerProviderVersionAdvisoryStatus::BehindLatest
        )
    })
}

fn is_still_installed(provider: &ServerProvider) -> bool {
    provider.installed
}

fn make_update_state(
    status: ServerProviderUpdateStateStatus,
    started_at: Option<String>,
    finished_at: Option<String>,
    message: impl Into<String>,
    output: Option<String>,
) -> ServerProviderUpdateState {
    ServerProviderUpdateState {
        status,
        started_at,
        finished_at,
        message: Some(message.into()),
        output: output.and_then(|output| ServerProviderUpdateStateOutput::try_from(output).ok()),
        extra: serde_json::Map::new(),
    }
}

/// The resolver keeps the lookup beside the other capabilities.
fn resolved_maintenance(mut capabilities: ProviderMaintenanceCapabilities) -> ResolvedMaintenance {
    let lookup_latest_version = capabilities.lookup_latest_version.take();
    ResolvedMaintenance {
        capabilities,
        lookup_latest_version,
    }
}

/// `phase` of `verifyFromRefresh`.
#[derive(Debug, Clone, Copy)]
enum VerifyPhase {
    PreUpdate,
    PostUpdate,
}

impl VerifyPhase {
    fn as_str(self) -> &'static str {
        match self {
            Self::PreUpdate => "pre-update",
            Self::PostUpdate => "post-update",
        }
    }
}

impl ProviderMaintenanceRunner {
    /// Instances with other homes or accounts can still run the binary this update replaces. The
    /// lock key names the package manager location, so other drivers there keep their own package.
    async fn instances_sharing_installation(
        &self,
        instance_id: &str,
        provider: &str,
        lock_key: &str,
    ) -> Result<Vec<String>, RegistryLost> {
        let registry = &self.services.provider_registry;
        let providers = registry.get_providers().await?;
        let others = providers
            .iter()
            .filter(|candidate| {
                candidate.instance_id != instance_id && candidate.driver == provider
            })
            .map(|candidate| async move {
                let capabilities = registry
                    .maintenance_capabilities(&candidate.instance_id, &candidate.driver, false)
                    .await?;
                Ok(capabilities
                    .update
                    .is_some_and(|update| update.lock_key == lock_key)
                    .then(|| candidate.instance_id.clone()))
            });
        let shared = try_join_all(others).await?;
        Ok(std::iter::once(instance_id.to_owned())
            .chain(shared.into_iter().flatten())
            .collect())
    }

    /// `verifyFromRefresh`.
    async fn verify_from_refresh(
        &self,
        refresh: Asked<'_, Vec<ServerProvider>>,
        provider: &str,
        maintenance_capabilities: &ResolvedMaintenance,
        instance_id: &str,
        phase: VerifyPhase,
    ) -> Result<VerifiedProviderRefresh, RegistryLost> {
        let mut refreshed_providers = refresh.await?;
        refreshed_providers.retain(|candidate| {
            candidate.driver == provider && candidate.instance_id == instance_id
        });
        let enrichment = join_all(refreshed_providers.iter().cloned().map(|refreshed| {
            enrich_provider_snapshot_with_version_advisory(
                &self.services.latest_versions,
                &self.services.http_client,
                now_iso,
                refreshed,
                Some(maintenance_capabilities),
                None,
            )
        }));
        Ok(match AssertUnwindSafe(enrichment).catch_unwind().await {
            Ok(verified_providers) => VerifiedProviderRefresh {
                verified_providers,
                advisory_enriched: true,
            },
            Err(_) => {
                tracing::warn!(
                    provider,
                    phase = phase.as_str(),
                    "Provider version verification failed"
                );
                VerifiedProviderRefresh {
                    verified_providers: refreshed_providers,
                    advisory_enriched: false,
                }
            }
        })
    }
}
