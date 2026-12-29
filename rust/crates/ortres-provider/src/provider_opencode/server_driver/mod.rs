//! Port of `packages/provider-opencode/src/server/driver.ts` lines 1–457;
//! `list_open_code2_workspace.rs` is the rest.

// Nothing calls the driver until the provider registry is built over the Rust drivers.
#![allow(dead_code)]
#![allow(clippy::result_large_err)]

mod list_open_code2_workspace;
mod sessions;

use std::collections::HashMap;
use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;
use ortres_shared::semver::compare_semver_versions;

use crate::provider_adapter_error::ProviderAdapterV2Error;
use crate::provider_adapter_input::ProviderAdapterV2OpenSessionInput;
use crate::provider_core::server_driver::{ProviderDriver, ProviderDriverMetadata};
use crate::provider_core::server_driver_snapshot::DriverSnapshotServices;
use crate::provider_core::server_id_allocator::IdAllocatorV2;
use crate::provider_core::server_maintenance_resolver::normalize_command_path;
use crate::provider_core::server_maintenance_resolver::npm_prefix::{
    NativeUpdateHooks, PackageManagedProviderMaintenanceResolver,
    make_package_managed_provider_maintenance_resolver,
};
use crate::provider_core::server_maintenance_resolver::{
    MiseProviderTool, NativeUpdate, PackageManagedProviderMaintenanceDefinition,
};
use crate::provider_core::server_provider_adapter::{
    OrchestrationV2ProviderCapabilities, ProviderAdapterV2, ProviderAdapterV2SessionRuntime,
    ProviderSelectionTransitionInput, ProviderSelectionTransitionPlan,
};
use crate::provider_core::server_snapshot_probe::Sleep;
use crate::provider_opencode::server_adapter::active_open_code_turn::{
    OpenCodeFlavor, OpenCodeLogWarning,
};
use crate::provider_opencode::server_adapter::input_provider_session_id::OpenCodeAdapterV2DriverServices;
use crate::provider_opencode::server_open_code_runtime::resolve_open_code_variant::{
    OpenCodeRuntime, RunOpenCodeCommandInput,
};
use crate::provider_opencode::server_open_code_server_owner::OpenCodeServerOwner;
use crate::provider_opencode::server_usage::OpenCodeUsageReader;
use crate::provider_opencode::server_v2_open_code2_client::OpenCode2Client;
use crate::provider_opencode::server_v2_open_code2_server::OpenCode2Server;
use crate::provider_opencode::server_v2_open_code2_service::OpenCodeService;
use crate::provider_opencode::server_version_probe::{
    HttpGetFn, OpenCodeRuntimeError as ProbeError, OpenCodeRuntimeProbeState, ProbedOpenCode,
    RunCommandFn, probe_open_code_runtime,
};
use crate::provider_opencode::settings::OpenCodeSettings;

pub use list_open_code2_workspace::create_open_code_provider_instance;
pub use sessions::{OpenCodeSessions, OpenCodeSessionsEnv, make_open_code_sessions};

/// Stands in for `makeOpenCode2AdapterV2`, so a host can watch the sessions OpenCode 2 gets.
pub type OpenCode2AdapterFactory =
    Arc<dyn Fn(&str, Arc<OpenCode2Server>) -> Arc<dyn ProviderAdapterV2> + Send + Sync>;

/// What a status check in another process found last. `None` before its first check.
pub type KnownRuntimeFn = Arc<dyn Fn() -> Option<ProbedOpenCode> + Send + Sync>;

pub type KeepOwnerFn = Arc<dyn Fn(&Arc<OpenCodeServerOwner>) + Send + Sync>;

/// The services `create` reads (`OpenCodeDriverEnv`).
#[derive(Clone)]
pub struct OpenCodeDriverEnv {
    /// `server_owner` is ignored: every instance makes its own.
    pub adapter: OpenCodeAdapterV2DriverServices,
    pub snapshot: DriverSnapshotServices,
    /// `HttpClient` as the version probe uses it.
    pub http_get: HttpGetFn,
    pub open_code2_client: OpenCode2Client,
    pub id_allocator: Arc<IdAllocatorV2>,
    /// Where the OpenCode 2 sessions' info lines go.
    pub log_info: OpenCodeLogWarning,
    /// `None` uses the OpenCode 2 adapter.
    pub open_code2_adapter: Option<OpenCode2AdapterFactory>,
    pub service: Arc<dyn OpenCodeService>,
    /// `OPENCODE_GO_USAGE_URL`.
    pub go_usage_url: String,
    pub sleep: Sleep,
    /// Told of each instance's server owners, so that the end of the process can stop them.
    pub keep_owner: KeepOwnerFn,
}

/// `makeOpenCodeDriver`: OpenCode, or a 1.x fork whose instances belong to another driver.
pub fn make_open_code_driver(
    flavor: OpenCodeFlavor,
    env: OpenCodeDriverEnv,
) -> ProviderDriver<OpenCodeSettings> {
    ProviderDriver::new(
        flavor.text.driver.to_string(),
        ProviderDriverMetadata {
            display_name: flavor.text.name.to_string(),
            supports_multiple_instances: Some(true),
            has_default_instance: None,
        },
        serde_json::json!(OpenCodeSettings::default()),
        Box::new(OpenCodeSettings::default),
        Box::new(move |input| {
            let (flavor, env) = (flavor.clone(), env.clone());
            async move {
                Ok(create_open_code_provider_instance(flavor, input, env)
                    .await?
                    .0)
            }
            .boxed()
        }),
        Some(Box::new(OpenCodeUsageReader::default())),
    )
}

/// A loopback server runs on this environment, but can outlive its CLI installation.
/// Its reported version may therefore differ from the installed executable after an update.
pub fn is_local_open_code_server_url(server_url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(server_url.trim()) else {
        return false;
    };
    if !matches!(url.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    host == "localhost"
        || host == "[::1]"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|address| address.octets()[0] == 127)
}

fn is_open_code_native_command_path(command_path: &str) -> bool {
    let normalized = normalize_command_path(command_path);
    normalized.ends_with("/.opencode/bin/opencode")
        || normalized.ends_with("/.opencode/bin/opencode.exe")
}

fn open_code_native_home(command_path: &str) -> Option<String> {
    let slashed = command_path.replace('\\', "/");
    let lower = slashed.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    let index = stem.strip_suffix("/.opencode/bin/opencode")?.len();
    Some(if index == 0 {
        "/".to_owned()
    } else {
        slashed[..index].to_owned()
    })
}

/// Update only within the installed package generation; 2.x converts the shared database in place.
pub fn open_code_update_for(generation: &str) -> PackageManagedProviderMaintenanceResolver {
    let v2 = generation == "v2";
    make_package_managed_provider_maintenance_resolver(
        PackageManagedProviderMaintenanceDefinition {
            provider: "opencode".to_owned(),
            npm_package_name: if v2 { "@opencode/cli" } else { "opencode-ai" }.to_owned(),
            native_update: Some(NativeUpdate {
                // `is_open_code_native_command_path` is the curl installer's own binary. Name the
                // method so OpenCode does not have to infer it from `process.execPath`, which
                // fails when the binary is launched through a wrapper or shim.
                args: ["upgrade", "--method", "curl"].map(str::to_owned).to_vec(),
                is_command_path: None,
                requires_command_path: Some(true),
            }),
            // mise's `opencode` follows releases into 2.x, so it would upgrade 1.x across that line.
            mise: Some(MiseProviderTool {
                tool: "opencode".to_owned(),
                upgrade: Some(v2),
            }),
        },
        NativeUpdateHooks {
            is_command_path: Some(Arc::new(is_open_code_native_command_path)),
            // The curl installer writes to `$HOME/.opencode/bin`, so point HOME at the install it
            // replaces.
            env: Some(Arc::new(|context| {
                open_code_native_home(&context.real_command_path)
                    .or_else(|| open_code_native_home(&context.resolved_command_path))
                    .map(|home| HashMap::from([("HOME".to_owned(), home)]))
                    .unwrap_or_default()
            })),
        },
    )
}

/// `makeOpenCodeRuntimeProbe` over this instance's `probeOpenCodeRuntime`, and `resolveRuntime`.
#[derive(Clone)]
pub(super) struct RuntimeProbe {
    state: OpenCodeRuntimeProbeState,
    /// Read first: only the process that checks the status notices an update.
    known: Option<KnownRuntimeFn>,
    run_command: RunCommandFn,
    http_get: HttpGetFn,
    binary_path: String,
    server_url: String,
    server_password: String,
    environment: Arc<HashMap<String, String>>,
}

impl RuntimeProbe {
    /// `probeRuntime(env)`.
    async fn run(
        &self,
        environment: HashMap<String, String>,
    ) -> Result<ProbedOpenCode, ProbeError> {
        probe_open_code_runtime(
            &self.run_command,
            &self.http_get,
            &self.binary_path,
            &self.server_url,
            &self.server_password,
            &environment,
        )
        .await
    }

    /// The probe of background reads, which must not let a mise shim install anything.
    fn offline(&self) -> BoxFuture<'static, Result<ProbedOpenCode, ProbeError>> {
        let probe = self.clone();
        async move {
            probe
                .run(provider_probe_environment(&probe.environment))
                .await
        }
        .boxed()
    }

    pub(super) async fn get(&self) -> Result<ProbedOpenCode, ProbeError> {
        self.state.get(self.offline()).await
    }

    pub(super) async fn refresh(&self) -> Result<ProbedOpenCode, ProbeError> {
        self.state.refresh(self.offline()).await
    }

    /// TypeScript's `lastSuccess` reads the cache, and only a 2.x result stays in it: a 1.x
    /// binary can be upgraded in place at any time.
    pub(super) async fn last_success(&self) -> Option<ProbedOpenCode> {
        let known = self.known.as_ref().and_then(|known| known());
        let probed = match known {
            Some(known) => Some(known),
            None => self.state.last_success().await,
        };
        probed.filter(|probed| probed.generation == "v2")
    }

    /// A mise shim cannot install OpenCode offline; a session or text generation the user started
    /// may, so without a cached result it probes once online and caches what mise installed.
    pub(super) async fn resolve(&self) -> Result<ProbedOpenCode, ProbeError> {
        if !self.server_url.trim().is_empty() {
            return self.get().await;
        }
        if let Some(probed) = self.last_success().await {
            return Ok(probed);
        }
        let probed = self.run((*self.environment).clone()).await?;
        self.state.record(probed.clone()).await;
        Ok(probed)
    }
}

/// `providerProbeEnvironment`.
fn provider_probe_environment(environment: &HashMap<String, String>) -> HashMap<String, String> {
    let mut probe = environment.clone();
    probe.insert("MISE_OFFLINE".to_owned(), "1".to_owned());
    probe
}

/// `runOpenCodeCommand` as the version probe calls it.
fn run_command_of(runtime: Arc<OpenCodeRuntime>) -> RunCommandFn {
    Arc::new(move |binary_path, args, environment| {
        let runtime = Arc::clone(&runtime);
        Box::pin(async move {
            runtime
                .run_open_code_command(&RunOpenCodeCommandInput {
                    binary_path,
                    args,
                    environment: Some(
                        environment
                            .into_iter()
                            .map(|(name, value)| (name, Some(value)))
                            .collect(),
                    ),
                    cwd: None,
                })
                .await
                .map(|result| result.stdout)
                .map_err(|error| error.detail)
        })
    })
}

fn is_v2(probed: Option<&ProbedOpenCode>) -> bool {
    probed.is_some_and(|probed| probed.generation == "v2")
}

/// `selectOpenCodeRuntimeAdapter`: hot reads use the last successful probe; session opens await
/// it to select the correct protocol.
struct SelectedAdapter {
    instance_id: String,
    probe: RuntimeProbe,
    v1: Arc<dyn ProviderAdapterV2>,
    v2: Arc<dyn ProviderAdapterV2>,
}

impl ProviderAdapterV2 for SelectedAdapter {
    fn instance_id(&self) -> &str {
        &self.instance_id
    }

    fn driver(&self) -> &str {
        "opencode"
    }

    fn get_capabilities(
        &self,
    ) -> BoxFuture<'static, Result<OrchestrationV2ProviderCapabilities, ProviderAdapterV2Error>>
    {
        let (probe, v1, v2) = (
            self.probe.clone(),
            Arc::clone(&self.v1),
            Arc::clone(&self.v2),
        );
        async move {
            let probed = probe.last_success().await;
            let adapter = if is_v2(probed.as_ref()) { v2 } else { v1 };
            let mut capabilities = adapter.get_capabilities().await?;
            if capabilities["turns"]["supportsNativeGoals"].is_null() {
                let supported = probed.as_ref().is_some_and(|probed| {
                    probed.generation == "v2"
                        && compare_semver_versions(&probed.version, "2.2.5").is_ge()
                });
                capabilities["turns"]["supportsNativeGoals"] = serde_json::json!(supported);
            }
            Ok(capabilities)
        }
        .boxed()
    }

    fn plan_selection_transition(
        &self,
        input: ProviderSelectionTransitionInput,
    ) -> BoxFuture<'static, Result<ProviderSelectionTransitionPlan, ProviderAdapterV2Error>> {
        let (probe, v1, v2) = (
            self.probe.clone(),
            Arc::clone(&self.v1),
            Arc::clone(&self.v2),
        );
        async move {
            let adapter = if is_v2(probe.last_success().await.as_ref()) {
                v2
            } else {
                v1
            };
            adapter.plan_selection_transition(input).await
        }
        .boxed()
    }

    fn open_session(
        &self,
        input: ProviderAdapterV2OpenSessionInput,
    ) -> BoxFuture<'static, Result<Arc<dyn ProviderAdapterV2SessionRuntime>, ProviderAdapterV2Error>>
    {
        let (probe, v1, v2) = (
            self.probe.clone(),
            Arc::clone(&self.v1),
            Arc::clone(&self.v2),
        );
        async move {
            let adapter = if is_v2(probe.resolve().await.ok().as_ref()) {
                v2
            } else {
                v1
            };
            adapter.open_session(input).await
        }
        .boxed()
    }
}

#[cfg(test)]
#[path = "driver_tests.rs"]
pub(crate) mod tests;
