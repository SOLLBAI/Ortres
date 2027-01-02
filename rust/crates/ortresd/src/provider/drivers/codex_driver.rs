#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! Port of `apps/server/src/provider/Drivers/CodexDriver.ts`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt as _, StreamExt as _};
use notify::{EventKind, RecursiveMode, Watcher as _};
use ortres_paths::expand_home_path;
use ortres_provider::claude_model_catalog::ServerProviderModel;
use ortres_provider::codex_launch_args::{
    ORTRES_CODEX_LAUNCH_ARGS_ENV, resolve_codex_launch_args,
};
use ortres_provider::provider_acp::server_adapter::acp_driver_services::provider_instance_variables;
use ortres_provider::provider_core::server_driver::{
    ProviderDriver, ProviderDriverCreateInput, ProviderDriverMetadata, ProviderInstance,
};
use ortres_provider::provider_core::server_driver_snapshot::{
    DriverIdentity, DriverSnapshot, DriverSnapshotHooks, DriverSnapshotInput,
    DriverSnapshotServices, make_driver_snapshot_with, snapshot_json,
};
use ortres_provider::provider_core::server_errors::ProviderDriverError;
use ortres_provider::provider_core::server_instance_environment::merge_provider_instance_environment;
use ortres_provider::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::ResolvedMaintenance;
use ortres_provider::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::{
    RegistryClient, make_cached_provider_maintenance_resolution,
};
use ortres_provider::provider_core::server_maintenance_resolver::npm_prefix::{
    NativeUpdateHooks, PackageManagedProviderMaintenanceResolver,
    make_package_managed_provider_maintenance_resolver,
    resolve_provider_maintenance_capabilities_effect,
};
use ortres_provider::provider_core::server_maintenance_resolver::{
    MiseProviderTool, NativeUpdate, PackageManagedProviderMaintenanceDefinition,
    ProviderMaintenanceResolutionContext,
};
use ortres_provider::provider_core::server_model_catalog::ProviderCatalog;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2;
use ortres_provider::provider_core::server_provider_auth_flow::ProviderSetupError;
use ortres_provider::provider_core::server_snapshot::{
    ManagedServerProvider as _, ProviderUsageLimitsReport,
};
use ortres_provider::provider_core::server_snapshot_probe::{Sleep, timeout_option};
use ortres_provider::server_status::resolve_provider_probe_timeout_ms;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::codex_home_layout::ensure_shadow_auth_is_private::{
    codex_continuation_identity, materialize_codex_shadow_home,
};
use super::codex_home_layout::{
    CodexSettings as CodexHomeSettings, codex_home_launch_args, resolve_codex_home_layout,
};
use super::codex_managed_provider::{
    MakeCodexManagedRuntime, ResolveManagedRuntime, make_managed_codex_instance,
};
use super::codex_usage::note_malformed_record::CODEX_USAGE_READER;
use crate::provider::codex_gateway::{
    InferenceGatewayAccess, make_codex_gateway_source, with_codex_gateway_status,
};
use crate::provider::codex_model_catalog::apply_codex_model_catalog;
use crate::provider::codex_provider::{
    CodexAppServerLaunch, CodexProviderServices, CodexSettings, CodexSetupMode,
    check_codex_provider_status, current_dir, make_codex_skills_probe, make_pending_codex_provider,
    with_codex_app_server_client,
};
use crate::provider::provider_compatibility::CompatibilityAdvisory;
use crate::provider::session_members::ResetCredit;
use crate::reset_credit_coordinator::{
    ProviderConsumeResetCreditOutcome, ResetCreditCoordinator, ServerProviderUsageLimits,
    ServerProviderUsageUnavailable, ServerProviderUsageUnavailableReason, UsageSnapshot,
    refresh_after_redemption,
};
use crate::text_generation::claude_text_generation::CliTextGenerationServices;
use crate::text_generation::codex_text_generation::{
    CodexModelsSource, CodexTextGenerationSettings, make_codex_text_generation,
};

pub(super) const DRIVER_KIND: &str = "codex";
/// `codex update` installs this channel's release, which can lag npm's latest tag.
const CODEX_NATIVE_CHANNEL: &str = "https://releases.openai.com/codex/channels/latest";
const CODEX_NATIVE_LOOKUP_TIMEOUT_MS: u64 = 4_000;
const CODEX_SKILLS_PROBE_TIMEOUT_MS: u64 = 20_000;
const RESET_CREDIT_TIMEOUT_MS: u64 = 20_000;
const AUTH_CHANGE_DEBOUNCE: Duration = Duration::from_millis(250);

/// `CODEX_STANDALONE_HOME_PATTERN` and the home before its match.
fn codex_standalone_home(command_path: &str) -> Option<String> {
    // Slash replacement and ASCII lowercasing keep every index.
    let normalized = command_path.replace('\\', "/").to_ascii_lowercase();
    let home = &normalized[..normalized.rfind("/packages/standalone/")?];
    // Keep root separators: `C:` is drive-relative, and an empty home is not `/`.
    let is_drive = matches!(home.as_bytes(), [drive, b':'] if drive.is_ascii_alphabetic());
    let end = home.len() + usize::from(home.is_empty() || is_drive);
    Some(command_path[..end].to_owned())
}

/// `makeCodexMaintenanceResolver`. Standalone updates locate their install through CODEX_HOME.
/// Account and auth-overlay homes can share an executable, so only the updater uses the
/// executable's owning home.
fn make_codex_maintenance_resolver(
    shared_home_path: String,
) -> PackageManagedProviderMaintenanceResolver {
    make_package_managed_provider_maintenance_resolver(
        PackageManagedProviderMaintenanceDefinition {
            provider: DRIVER_KIND.to_owned(),
            npm_package_name: "@openai/codex".to_owned(),
            mise: Some(MiseProviderTool {
                tool: "codex".to_owned(),
                upgrade: None,
            }),
            native_update: Some(NativeUpdate {
                args: vec!["update".to_owned()],
                is_command_path: None,
                requires_command_path: Some(true),
            }),
        },
        NativeUpdateHooks {
            is_command_path: Some(Arc::new(|command_path: &str| {
                codex_standalone_home(command_path).is_some()
            })),
            env: Some(Arc::new(
                move |context: &ProviderMaintenanceResolutionContext| {
                    let home = codex_standalone_home(&context.real_command_path)
                        .or_else(|| codex_standalone_home(&context.resolved_command_path))
                        .unwrap_or_else(|| shared_home_path.clone());
                    HashMap::from([("CODEX_HOME".to_owned(), home)])
                },
            )),
        },
    )
}

/// `/^rust-v(\d+\.\d+\.\d+)$/`.
fn native_release_version(tag_name: &str) -> Option<String> {
    let version = tag_name.strip_prefix("rust-v")?;
    let parts: Vec<&str> = version.split('.').collect();
    let is_number = |part: &&str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    (parts.len() == 3 && parts.iter().all(is_number)).then(|| version.to_owned())
}

/// `withCodexNativeLatestVersion`.
fn with_codex_native_latest_version(
    mut resolved: ResolvedMaintenance,
    http_client: &Arc<dyn RegistryClient>,
    sleep: &Sleep,
) -> ResolvedMaintenance {
    let update = resolved.capabilities.update.as_ref();
    if update.is_none_or(|update| update.lock_key != "codex-native") {
        return resolved;
    }
    let (http_client, sleep) = (Arc::clone(http_client), Arc::clone(sleep));
    resolved.capabilities.latest_version = Some(None);
    resolved.capabilities.latest_version_cache_key = Some(CODEX_NATIVE_CHANNEL.to_owned());
    resolved.lookup_latest_version = Some(Arc::new(move || {
        let request = http_client.get(CODEX_NATIVE_CHANNEL.to_owned(), "*/*");
        let sleep = Arc::clone(&sleep);
        Box::pin(async move {
            let (status, body) = timeout_option(&sleep, CODEX_NATIVE_LOOKUP_TIMEOUT_MS, request)
                .await?
                .ok()?;
            if !(200..300).contains(&status) {
                return None;
            }
            let release: Value = serde_json::from_str(&body).ok()?;
            native_release_version(release["tag_name"].as_str()?)
        })
    }));
    resolved
}

/// `snapshot.applyUsageLimits`.
pub type OnUsageLimits =
    Arc<dyn Fn(ProviderUsageLimitsReport) -> BoxFuture<'static, ()> + Send + Sync>;

/// `installation.compatibility` for a version a session runs. An error refuses the session.
pub type CheckCompatibility = Arc<
    dyn Fn(String) -> BoxFuture<'static, Result<Option<CompatibilityAdvisory>, ProviderSetupError>>
        + Send
        + Sync,
>;

/// [`CheckCompatibility`] by a policy of this process.
pub fn check_compatibility(
    compatibility: Arc<dyn Fn(&str) -> Option<CompatibilityAdvisory> + Send + Sync>,
) -> CheckCompatibility {
    Arc::new(move |version| {
        let compatibility = Arc::clone(&compatibility);
        async move { Ok(compatibility(&version)) }.boxed()
    })
}

/// The settings with the `CODEX_HOME` of the environment, unless they name a home themselves.
pub fn codex_home_config(
    config: &CodexSettings,
    environment: &HashMap<String, String>,
) -> CodexSettings {
    let environment_home = environment
        .get("CODEX_HOME")
        .filter(|home| !js_trim(home).is_empty());
    match environment_home {
        Some(environment_home) if js_trim(&config.home_path).is_empty() => CodexSettings {
            home_path: environment_home.clone(),
            ..config.clone()
        },
        _ => config.clone(),
    }
}

/// The options of `createCodexAdapterV2`.
#[derive(Clone)]
pub struct CodexAdapterV2Options {
    pub on_usage_limits: OnUsageLimits,
    pub models: CodexModelsSource,
    pub resolve_runtime: Option<ResolveManagedRuntime>,
    pub compatibility: Option<CheckCompatibility>,
    pub codex_version: Arc<dyn Fn() -> BoxFuture<'static, Option<String>> + Send + Sync>,
}

/// `createCodexAdapterV2`; the error text is its cause.
pub type CreateCodexAdapterV2 = Arc<
    dyn Fn(
            ProviderDriverCreateInput<CodexSettings>,
            CodexAdapterV2Options,
        ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2>, String>>
        + Send
        + Sync,
>;

/// `fileSystem.watch(directory)`: the path of each changed entry.
pub type WatchDirectory =
    Arc<dyn Fn(String) -> BoxStream<'static, Result<String, notify::Error>> + Send + Sync>;

/// `CodexDriverEnv`.
#[derive(Clone)]
pub struct CodexDriverEnv {
    pub snapshot: DriverSnapshotServices,
    pub codex: CodexProviderServices,
    /// `HostProcess.Environment` and `HostProcess.Platform`; its home is in `codex`.
    pub host_environment: HashMap<String, String>,
    pub platform: String,
    pub gateway: Option<Arc<dyn InferenceGatewayAccess>>,
    /// `modelCatalog.refreshInBackground`.
    pub refresh_model_catalog: Arc<dyn Fn() + Send + Sync>,
    /// `modelCatalog.current("codex")`.
    pub current_model_catalog: Arc<dyn Fn() -> Option<ProviderCatalog> + Send + Sync>,
    pub reset_credits: Arc<ResetCreditCoordinator>,
    /// `installation.compatibility`.
    pub compatibility: Arc<dyn Fn(&str) -> Option<CompatibilityAdvisory> + Send + Sync>,
    pub text_generation: CliTextGenerationServices,
    /// `chatGptModels`; the error is its text.
    pub chat_gpt_models: Arc<
        dyn Fn(String, Vec<Value>) -> BoxFuture<'static, Result<Vec<Value>, String>> + Send + Sync,
    >,
    pub watch: WatchDirectory,
    pub create_codex_adapter_v2: CreateCodexAdapterV2,
    pub make_codex_managed_runtime: MakeCodexManagedRuntime,
}

impl CodexDriverEnv {
    pub(super) fn merge_environment(&self, environment: &[Value]) -> HashMap<String, String> {
        merge_provider_instance_environment(
            Some(&provider_instance_variables(environment)),
            &self.host_environment,
            &self.codex.home,
            &self.platform,
        )
    }
}

/// `chatGptModels` with the live `HttpClient`.
pub fn live_chat_gpt_models(
    access_token: String,
    native_models: Vec<Value>,
) -> BoxFuture<'static, Result<Vec<Value>, String>> {
    async move {
        crate::codex_chat_gpt_models::chat_gpt_models(&access_token, &native_models)
            .await
            .map_err(|error| error.to_string())
    }
    .boxed()
}

/// The live `fileSystem.watch`.
pub fn watch_directory(directory: String) -> BoxStream<'static, Result<String, notify::Error>> {
    let (events, received) = tokio::sync::mpsc::unbounded_channel();
    let started = notify::recommended_watcher(move |event| {
        let _ = events.send(event);
    })
    .and_then(|mut watcher| {
        watcher.watch(Path::new(&directory), RecursiveMode::NonRecursive)?;
        Ok(watcher)
    });
    let watcher = match started {
        Ok(watcher) => watcher,
        Err(error) => return futures::stream::iter([Err(error)]).boxed(),
    };
    let watch = (Some(watcher), received, directory);
    futures::stream::unfold(watch, |(watcher, mut received, directory)| async move {
        let watcher = watcher?;
        let event: notify::Result<notify::Event> = received.recv().await?;
        // On Windows a watch outlives its deleted directory and reports it without pause.
        let is_gone = matches!(&event, Ok(event) if matches!(event.kind, EventKind::Remove(_)))
            && !Path::new(&directory).exists();
        let watcher = (event.is_ok() && !is_gone).then_some(watcher);
        let paths: Vec<_> = match event {
            Ok(event) => event
                .paths
                .iter()
                .map(|path| Ok(path.to_string_lossy().into_owned()))
                .collect(),
            Err(error) => vec![Err(error)],
        };
        let paths = futures::stream::iter(paths);
        Some((paths, (watcher, received, directory)))
    })
    .flatten()
    .boxed()
}

/// A task that ends with its owner, as `Effect.forkScoped` does.
pub(super) struct AbortOnDrop(pub(super) tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn is_auth_file(path: &str) -> bool {
    Path::new(path)
        .file_name()
        .is_some_and(|name| name == "auth.json")
}

fn is_not_found(error: &notify::Error) -> bool {
    match &error.kind {
        notify::ErrorKind::PathNotFound => true,
        notify::ErrorKind::Io(error) => error.kind() == std::io::ErrorKind::NotFound,
        _ => false,
    }
}

/// Runs `refresh` once each burst of changes to auth.json has been quiet for the debounce time.
async fn refresh_on_auth_change<Refresh: Future<Output = ()>>(
    changes: BoxStream<'static, Result<String, notify::Error>>,
    sleep: Sleep,
    refresh: impl Fn() -> Refresh,
) {
    let mut failure = None;
    let mut changes = std::pin::pin!(changes.filter_map(|change| {
        std::future::ready(match change {
            Ok(path) => is_auth_file(&path).then_some(Ok(())),
            Err(error) => Some(Err(error)),
        })
    }));
    let mut is_open = true;
    while is_open && failure.is_none() {
        match changes.next().await {
            None => return,
            Some(Err(error)) => {
                failure = Some(error);
                break;
            }
            Some(Ok(())) => {}
        }
        loop {
            tokio::select! {
                () = sleep(AUTH_CHANGE_DEBOUNCE) => break,
                change = changes.next() => match change {
                    Some(Ok(())) => {}
                    Some(Err(error)) => {
                        failure = Some(error);
                        break;
                    }
                    None => {
                        is_open = false;
                        break;
                    }
                },
            }
        }
        if failure.is_none() {
            refresh().await;
        }
    }
    if let Some(error) = failure.filter(|error| !is_not_found(error)) {
        tracing::warn!(%error, "Could not watch the Codex home for sign-in changes.");
    }
}

pub(super) fn apply_usage_limits(snapshot: &DriverSnapshot<CodexSettings>) -> OnUsageLimits {
    let snapshot = Arc::clone(snapshot);
    Arc::new(move |update| {
        let snapshot = Arc::clone(&snapshot);
        async move { snapshot.apply_usage_limits(update).await }.boxed()
    })
}

/// `snapshot.getSnapshot` mapped to its models.
pub(super) fn snapshot_models(snapshot: &DriverSnapshot<CodexSettings>) -> CodexModelsSource {
    let snapshot = Arc::clone(snapshot);
    Arc::new(move || {
        let snapshot = Arc::clone(&snapshot);
        async move { models_of(snapshot_json(&snapshot).await) }.boxed()
    })
}

/// The models of a `ServerProvider`.
pub fn models_of(mut snapshot: Value) -> Vec<ServerProviderModel> {
    serde_json::from_value(snapshot["models"].take()).unwrap_or_else(|error| {
        tracing::error!(%error, "The Codex snapshot has an unreadable model.");
        Vec::new()
    })
}

pub(super) fn text_generation_settings(settings: &CodexSettings) -> CodexTextGenerationSettings {
    CodexTextGenerationSettings {
        binary_path: settings.binary_path.clone(),
        home_path: settings.home_path.clone(),
        launch_args: settings.launch_args.clone(),
        custom_models: json!(settings.custom_models),
    }
}

/// `Pick<ServerProvider, "usageLimits">` of a snapshot.
fn usage_snapshot(snapshot: &Value) -> UsageSnapshot {
    let limits = &snapshot["usageLimits"];
    let usage_limits = limits["checkedAt"].as_str().map(|checked_at| {
        let reason = match limits["unavailable"]["reason"].as_str() {
            Some("unsupported") => Some(ServerProviderUsageUnavailableReason::Unsupported),
            Some("probeFailed") => Some(ServerProviderUsageUnavailableReason::ProbeFailed),
            _ => None,
        };
        ServerProviderUsageLimits {
            checked_at: checked_at.to_owned(),
            unavailable: reason.map(|reason| ServerProviderUsageUnavailable {
                reason,
                message: limits["unavailable"]["message"].as_str().map(str::to_owned),
            }),
        }
    });
    UsageSnapshot { usage_limits }
}

fn reset_credit_outcome(outcome: &Value) -> Result<ProviderConsumeResetCreditOutcome, String> {
    [
        ProviderConsumeResetCreditOutcome::Reset,
        ProviderConsumeResetCreditOutcome::NothingToReset,
        ProviderConsumeResetCreditOutcome::NoCredit,
        ProviderConsumeResetCreditOutcome::AlreadyRedeemed,
    ]
    .into_iter()
    .find(|known| outcome == known.as_str())
    .ok_or_else(|| format!("Unknown reset credit outcome: {outcome}"))
}

/// The use of the reset credit by `codex app-server`.
pub async fn consume_reset_credit(
    services: &CodexProviderServices,
    launch: &CodexAppServerLaunch,
    idempotency_key: String,
    credit_id: Option<String>,
) -> Result<ProviderConsumeResetCreditOutcome, String> {
    let consume = async {
        let (session, _) = with_codex_app_server_client(services, launch, &current_dir()).await?;
        let mut payload = json!({ "idempotencyKey": idempotency_key });
        if let Some(credit_id) = credit_id {
            payload["creditId"] = json!(credit_id);
        }
        let response = session
            .client
            .request("account/rateLimitResetCredit/consume", Some(&payload))
            .await;
        session.close().await;
        response
    };
    let response = timeout_option(&services.commands.sleep, RESET_CREDIT_TIMEOUT_MS, consume)
        .await
        .ok_or("Codex did not answer in time.")?
        .map_err(|error| error.to_string())?;
    reset_credit_outcome(&response.unwrap_or_default()["outcome"])
}

fn into_map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

/// The instance, and what `ProviderInstance` cannot hold.
pub struct CodexDriverInstance {
    pub instance: ProviderInstance,
    pub snapshot: DriverSnapshot<CodexSettings>,
    pub managed_runtime: Option<ResolveManagedRuntime>,
    pub reset_credit: Option<ResetCredit>,
}

pub async fn create_codex_provider_instance(
    input: ProviderDriverCreateInput<CodexSettings>,
    env: CodexDriverEnv,
) -> Result<(ProviderInstance, DriverSnapshot<CodexSettings>), ProviderDriverError> {
    let made = create_codex_instance(input, env).await?;
    Ok((made.instance, made.snapshot))
}

/// `CodexDriver.create`.
pub async fn create_codex_instance(
    input: ProviderDriverCreateInput<CodexSettings>,
    env: CodexDriverEnv,
) -> Result<CodexDriverInstance, ProviderDriverError> {
    if input.config.setup_mode == Some(CodexSetupMode::Managed) {
        return make_managed_codex_instance(input, env).await;
    }
    let failure = {
        let instance_id = input.instance_id.clone();
        move |detail: String, cause: Option<String>| ProviderDriverError {
            driver: DRIVER_KIND.to_owned(),
            instance_id: instance_id.clone(),
            detail,
            cause,
        }
    };
    let process_env = Arc::new(env.merge_environment(&input.environment));
    let home = env.codex.home.clone();
    let home_config = codex_home_config(&input.config, &process_env);
    let home_layout = resolve_codex_home_layout(
        &CodexHomeSettings {
            home_path: home_config.home_path.clone(),
            shadow_home_path: home_config.shadow_home_path.clone(),
        },
        &home,
    );
    let continuation_identity = codex_continuation_identity(&home_layout);
    let identity = DriverIdentity::with_continuation(continuation_identity.clone(), &input);
    materialize_codex_shadow_home(&home_layout)
        .map_err(|cause| failure(cause.message(), Some(cause.to_string())))?;
    let effective_config = CodexSettings {
        enabled: input.enabled,
        binary_path: expand_home_path(&input.config.binary_path, &home),
        home_path: home_layout.effective_home_path.clone().unwrap_or_default(),
        launch_args: codex_home_launch_args(&home_layout, &input.config.launch_args),
        ..input.config.clone()
    };

    let resolve_maintenance = {
        let resolver = Arc::new(make_codex_maintenance_resolver(
            home_layout.shared_home_path.clone(),
        ));
        let services = env.snapshot.clone();
        let (binary_path, process_env) = (
            effective_config.binary_path.clone(),
            Arc::clone(&process_env),
        );
        make_cached_provider_maintenance_resolution(move || {
            let (resolver, services) = (Arc::clone(&resolver), services.clone());
            let (binary_path, process_env) = (binary_path.clone(), Arc::clone(&process_env));
            Box::pin(async move {
                let resolved = resolve_provider_maintenance_capabilities_effect(
                    &services.maintenance,
                    resolver.as_ref(),
                    Some(&binary_path),
                    Some((*process_env).clone()),
                )
                .await;
                with_codex_native_latest_version(
                    resolved,
                    &services.http_client,
                    &services.commands.sleep,
                )
            })
        })
    };

    let gateway = || make_codex_gateway_source(env.gateway.clone(), &input.instance_id, None);
    let status_gateway = Arc::new(gateway());
    // Classify with the in-memory manifest, so a slow or hung fetch never delays the check.
    let check: Arc<dyn Fn() -> BoxFuture<'static, Map<String, Value>> + Send + Sync> = {
        let (env, settings) = (env.clone(), effective_config.clone());
        let process_env = Arc::clone(&process_env);
        Arc::new(move || {
            let (env, settings) = (env.clone(), settings.clone());
            let (process_env, gateway) = (Arc::clone(&process_env), Arc::clone(&status_gateway));
            async move {
                (env.refresh_model_catalog)();
                let catalog = (env.current_model_catalog)();
                let (draft, resolution) = futures::join!(
                    check_codex_provider_status(&env.codex, &settings, None, &process_env, None),
                    gateway.resolution(),
                );
                let draft = apply_codex_model_catalog(&Value::Object(draft), catalog.as_ref());
                with_codex_gateway_status(into_map(draft), resolution.as_ref())
            }
            .boxed()
        })
    };
    let pending = make_pending_codex_provider(&effective_config, &(env.codex.now_iso)());
    let initial = apply_codex_model_catalog(
        &Value::Object(pending),
        (env.current_model_catalog)().as_ref(),
    );
    let snapshot = make_driver_snapshot_with(
        DriverSnapshotInput {
            settings: effective_config.clone(),
            identity,
            resolve_maintenance,
            initial: into_map(initial),
            check,
            enrich_version_advisory: true,
        },
        DriverSnapshotHooks::default(),
        &env.snapshot,
    )
    .await
    .map_err(|cause| {
        failure(
            format!("Failed to build Codex snapshot: {cause}"),
            Some(cause),
        )
    })?;

    let version_snapshot = Arc::clone(&snapshot);
    let orchestration_adapter = (env.create_codex_adapter_v2)(
        ProviderDriverCreateInput {
            config: home_config,
            ..input.clone()
        },
        CodexAdapterV2Options {
            on_usage_limits: apply_usage_limits(&snapshot),
            models: snapshot_models(&snapshot),
            resolve_runtime: None,
            compatibility: Some(check_compatibility(Arc::clone(&env.compatibility))),
            codex_version: Arc::new(move || {
                let snapshot = Arc::clone(&version_snapshot);
                async move {
                    let version = snapshot_json(&snapshot).await["version"].take();
                    version.as_str().map(str::to_owned)
                }
                .boxed()
            }),
        },
    )
    .await
    .map_err(|cause| {
        failure(
            "Failed to build Codex orchestration adapter.".to_owned(),
            Some(cause),
        )
    })?;
    let text_generation = make_codex_text_generation(
        text_generation_settings(&effective_config),
        Some(
            process_env
                .iter()
                .map(|(name, value)| (name.clone(), value.clone()))
                .collect(),
        ),
        Some(snapshot_models(&snapshot)),
        None,
        Some(gateway()),
        env.text_generation.clone(),
    );

    let launch = Arc::new(CodexAppServerLaunch {
        binary_path: effective_config.binary_path.clone(),
        home_path: effective_config.home_path.clone(),
        launch_args: resolve_codex_launch_args(
            Some(&effective_config.launch_args),
            process_env
                .get(ORTRES_CODEX_LAUNCH_ARGS_ENV)
                .map(String::as_str),
        ),
        environment: (*process_env).clone(),
    });
    // Redemption spends account credit; serialize by the auth.json directory. Auth overlays use
    // the effective home; the continuation key would conflate them with shared homes.
    let account_key = home_layout
        .effective_home_path
        .clone()
        .unwrap_or_else(|| home_layout.shared_home_path.clone());

    // `codex login` and `codex logout` rewrite auth.json outside Ortres.
    let auth_watch = effective_config.enabled.then(|| {
        let changes = (env.watch)(account_key.clone());
        let sleep = Arc::clone(&env.codex.commands.sleep);
        let snapshot = Arc::downgrade(&snapshot);
        AbortOnDrop(tokio::spawn(refresh_on_auth_change(
            changes,
            sleep,
            move || {
                let snapshot = snapshot.upgrade();
                async move {
                    if let Some(snapshot) = snapshot {
                        snapshot.refresh().await;
                    }
                }
            },
        )))
    });

    let snapshot_for_cwd = {
        let snapshot = Arc::clone(&snapshot);
        let probe = Arc::new(make_codex_skills_probe(env.codex.clone()));
        let (launch, failure) = (Arc::clone(&launch), failure.clone());
        let sleep = Arc::clone(&env.codex.commands.sleep);
        let timeout_ms =
            resolve_provider_probe_timeout_ms("codex", CODEX_SKILLS_PROBE_TIMEOUT_MS, &process_env);
        let enabled = effective_config.enabled;
        move |cwd: &str| {
            // The watch lives as long as this instance.
            let _ = &auth_watch;
            let (snapshot, probe) = (Arc::clone(&snapshot), Arc::clone(&probe));
            let (launch, sleep) = (Arc::clone(&launch), Arc::clone(&sleep));
            let (failure, cwd) = (failure.clone(), cwd.to_owned());
            async move {
                let mut machine_snapshot = snapshot_json(&snapshot).await;
                if !enabled {
                    return Ok(machine_snapshot);
                }
                let skills = timeout_option(&sleep, timeout_ms, probe.probe(&launch, &cwd))
                    .await
                    .ok_or_else(|| "Codex did not list its skills in time.".to_owned())
                    .and_then(|skills| skills.map_err(|error| error.to_string()))
                    .map_err(|cause| {
                        failure(
                            format!("Failed to probe Codex skills for '{cwd}'"),
                            Some(cause),
                        )
                    })?;
                machine_snapshot["skills"] = json!(skills);
                Ok(machine_snapshot)
            }
            .boxed()
        }
    };

    let reset_credit = ResetCredit {
        claim: {
            let (launch, account_key) = (Arc::clone(&launch), account_key.clone());
            Arc::new(move |credit_id| {
                let mut claim = json!({
                    "driver": DRIVER_KIND,
                    "accountKey": account_key,
                    "binaryPath": launch.binary_path,
                    "homePath": launch.home_path,
                    "launchArgs": launch.launch_args,
                    "environment": launch.environment,
                });
                if let Some(credit_id) = credit_id.filter(|id| !id.trim().is_empty()) {
                    claim["creditId"] = json!(credit_id.trim());
                }
                std::future::ready(claim).boxed()
            })
        },
        confirm: {
            let (snapshot, failure) = (Arc::clone(&snapshot), failure.clone());
            Arc::new(move |outcome| {
                let (snapshot, failure) = (Arc::clone(&snapshot), failure.clone());
                async move {
                    let before = usage_snapshot(&snapshot_json(&snapshot).await);
                    let confirmed = refresh_after_redemption(outcome, before, || async {
                        usage_snapshot(&json!(snapshot.refresh().await))
                    })
                    .await;
                    if confirmed {
                        return Ok(());
                    }
                    let detail = "The reset was applied, but Codex could not confirm the new limits. Refresh to check.";
                    Err(failure(detail.to_owned(), None))
                }
                .boxed()
            })
        },
    };
    let consume_reset_credit = {
        let (confirm, codex) = (Arc::clone(&reset_credit.confirm), env.codex.clone());
        let coordinator = Arc::clone(&env.reset_credits);
        let failure = failure.clone();
        move |credit_id: Option<String>| {
            let (confirm, codex) = (Arc::clone(&confirm), codex.clone());
            let (coordinator, launch) = (Arc::clone(&coordinator), Arc::clone(&launch));
            let (failure, account_key) = (failure.clone(), account_key.clone());
            async move {
                let outcome = coordinator
                    .redeem(
                        &account_key,
                        |key| consume_reset_credit(&codex, &launch, key, credit_id.clone()),
                        None,
                    )
                    .await
                    .map_err(|cause| {
                        failure(
                            "Codex could not redeem the reset credit.".to_owned(),
                            Some(cause),
                        )
                    })?;
                confirm(outcome).await?;
                Ok(outcome.as_str().to_owned())
            }
            .boxed()
        }
    };

    let instance = ProviderInstance {
        instance_id: input.instance_id,
        driver_kind: DRIVER_KIND.to_owned(),
        continuation_identity,
        display_name: input.display_name,
        accent_color: input.accent_color,
        enabled: input.enabled,
        snapshot: snapshot_json(&snapshot).await,
        snapshot_for_cwd: Some(Box::new(snapshot_for_cwd)),
        workspace_rescans: None,
        refresh_models: None,
        invalidate_caches: None,
        after_update: None,
        consume_reset_credit: Some(Box::new(consume_reset_credit)),
        orchestration_adapter,
        text_generation: Arc::new(text_generation),
        auth: None,
        acp_session_management: None,
    };
    Ok(CodexDriverInstance {
        instance,
        snapshot,
        managed_runtime: None,
        reset_credit: Some(reset_credit),
    })
}

/// `CodexDriver`.
pub fn codex_driver(env: CodexDriverEnv) -> ProviderDriver<CodexSettings> {
    ProviderDriver::new(
        DRIVER_KIND.to_owned(),
        ProviderDriverMetadata {
            display_name: "Codex".to_owned(),
            supports_multiple_instances: Some(true),
            has_default_instance: None,
        },
        json!(CodexSettings::default()),
        Box::new(CodexSettings::default),
        Box::new(move |input| {
            let env = env.clone();
            async move { Ok(create_codex_provider_instance(input, env).await?.0) }.boxed()
        }),
        Some(Box::new(CODEX_USAGE_READER)),
    )
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "codex_driver_tests.rs"]
pub(super) mod tests;
