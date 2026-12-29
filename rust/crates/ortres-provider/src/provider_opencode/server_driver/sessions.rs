//! What the sessions of an OpenCode instance run on: `driver.ts` lines 291–442 without the status
//! and the maintenance. A host whose instances another process keeps makes this alone.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::json;

use super::list_open_code2_workspace::lock;
use super::{
    KnownRuntimeFn, OpenCode2AdapterFactory, RuntimeProbe, SelectedAdapter, run_command_of,
};
use crate::provider_acp::server_adapter::acp_driver_services::provider_instance_variables;
use crate::provider_core::server_driver::ProviderDriverCreateInput;
use crate::provider_core::server_id_allocator::IdAllocatorV2;
use crate::provider_core::server_instance_environment::merge_provider_instance_environment;
use crate::provider_core::server_provider_adapter::ProviderAdapterV2;
use crate::provider_opencode::server_adapter::active_open_code_turn::{
    OpenCodeFlavor, OpenCodeLogWarning,
};
use crate::provider_opencode::server_adapter::input_provider_session_id::{
    OpenCodeAdapterV2DriverServices, create_open_code_adapter_v2,
};
use crate::provider_opencode::server_adapter::task_session_id::make_open_code_server_owner;
use crate::provider_opencode::server_gateway::OpenCodeGatewaySource;
use crate::provider_opencode::server_gateway_source::make_open_code_gateway_source;
use crate::provider_opencode::server_open_code_runtime::resolve_open_code_variant::{
    OpenCodeRuntime, OpenCodeServerProcess as RunningServer, StartOpenCodeServerProcessInput,
};
use crate::provider_opencode::server_open_code_server_owner::{
    EnvironmentKeyFn, OpenCodeServerOwner, OpenCodeServerOwnerInput, OpenCodeServerProcess,
    PrepareEnvironment,
};
use crate::provider_opencode::server_v2_adapter::shell::{
    OpenCode2AdapterServices, make as make_open_code2_adapter_v2,
};
use crate::provider_opencode::server_v2_adapter::{OpenCode2Timeouts, file_stat};
use crate::provider_opencode::server_v2_open_code2_client::OpenCode2Client;
use crate::provider_opencode::server_v2_open_code2_server::{
    OpenCode2Runtime, OpenCode2Server, OpenCode2ServerInput,
};
use crate::provider_opencode::server_version_probe::{HttpGetFn, RunCommandFn};
use crate::provider_opencode::settings::OpenCodeSettings;

pub struct OpenCodeSessionsEnv {
    /// `server_owner` is ignored: every instance makes its own.
    pub adapter: OpenCodeAdapterV2DriverServices,
    pub http_get: HttpGetFn,
    pub open_code2_client: OpenCode2Client,
    pub id_allocator: Arc<IdAllocatorV2>,
    pub log_info: OpenCodeLogWarning,
    /// `None` uses the OpenCode 2 adapter.
    pub open_code2_adapter: Option<OpenCode2AdapterFactory>,
    /// The runtime that a status check in another process found last.
    pub known_runtime: Option<KnownRuntimeFn>,
}

pub struct OpenCodeSessions {
    pub adapter: Arc<dyn ProviderAdapterV2>,
    /// The pooled 1.x `serve`.
    pub server_owner: Arc<OpenCodeServerOwner>,
    pub open_code2: Arc<OpenCode2Server>,
    pub(super) settings: OpenCodeSettings,
    pub(super) environment: Arc<HashMap<String, String>>,
    pub(super) run_command: RunCommandFn,
    pub(super) probe: RuntimeProbe,
    pub(super) gateway: Arc<dyn OpenCodeGatewaySource>,
}

pub(super) fn process_env(
    environment: &HashMap<String, String>,
) -> HashMap<String, Option<String>> {
    environment
        .iter()
        .map(|(name, value)| (name.clone(), Some(value.clone())))
        .collect()
}

/// `effectiveConfig`.
fn effective_config(
    input: &ProviderDriverCreateInput<OpenCodeSettings>,
    home: &str,
) -> OpenCodeSettings {
    OpenCodeSettings {
        enabled: input.enabled,
        binary_path: ortres_paths::expand_home_path(&input.config.binary_path, home),
        // The instance registry has already read a referenced password from its secret provider.
        server_password: json!(input.config.server_password.as_str().unwrap_or_default()),
        ..input.config.clone()
    }
}

/// The gateway's preparation, then the flavor's.
fn prepare_with(
    gateway: Arc<dyn OpenCodeGatewaySource>,
    flavor: Option<PrepareEnvironment>,
) -> PrepareEnvironment {
    Arc::new(move |environment| {
        let (gateway, flavor) = (gateway.for_process(environment), flavor.clone());
        Box::pin(async move {
            let (environment, release) = gateway.await;
            let Some(flavor) = flavor else {
                return (environment, release);
            };
            let (environment, release_flavor) = flavor(environment).await;
            let both: Box<dyn Fn() + Send + Sync> = Box::new(move || {
                release_flavor();
                release();
            });
            (environment, both)
        })
    })
}

fn environment_key_with(
    gateway: Arc<dyn OpenCodeGatewaySource>,
    flavor: Option<EnvironmentKeyFn>,
) -> EnvironmentKeyFn {
    Arc::new(move || {
        let (gateway, flavor) = (gateway.process_key(), flavor.clone());
        Box::pin(async move {
            let mut key = gateway.await;
            if let Some(flavor) = flavor {
                key.push_str(&flavor().await);
            }
            key
        })
    })
}

/// `OpenCodeRuntime`'s server slices for [`OpenCode2Server`]. A process is known by its url.
fn open_code2_runtime(runtime: &Arc<OpenCodeRuntime>) -> OpenCode2Runtime {
    let servers = Arc::<Mutex<HashMap<String, Arc<RunningServer>>>>::default();
    let (started, exiting, checked, closed) = (
        Arc::clone(&servers),
        Arc::clone(&servers),
        Arc::clone(&servers),
        servers,
    );
    let runtime = Arc::clone(runtime);
    OpenCode2Runtime {
        start: Arc::new(
            move |binary_path, directory, server_password, environment, _verify| {
                let (runtime, started) = (Arc::clone(&runtime), Arc::clone(&started));
                Box::pin(async move {
                    let server = runtime
                        .start_open_code_server_process(&StartOpenCodeServerProcessInput {
                            binary_path,
                            directory,
                            server_password,
                            environment,
                            // The default check is the 1.x one. `OpenCode2Server` asks
                            // `/api/info` before it lends the process.
                            verify: Some(Arc::new(|_| Box::pin(async { Ok(String::new()) }))),
                            ..StartOpenCodeServerProcessInput::default()
                        })
                        .await?;
                    let process = OpenCodeServerProcess {
                        url: server.url.clone(),
                        server_password: server.server_password.clone(),
                        version: server.version.clone(),
                    };
                    lock(&started).insert(process.url.clone(), Arc::new(server));
                    Ok(process)
                })
            },
        ),
        wait_exit: Arc::new(move |process| {
            let server = lock(&exiting).get(&process.url).cloned();
            Box::pin(async move {
                match server {
                    Some(server) => server.exit_code().await,
                    None => 0,
                }
            })
        }),
        is_running: Arc::new(move |process| {
            let server = lock(&checked).get(&process.url).cloned();
            Box::pin(async move {
                match server {
                    Some(server) => server.is_running().await,
                    None => false,
                }
            })
        }),
        close_server: Arc::new(move |process| {
            let server = lock(&closed).remove(&process.url);
            Box::pin(async move {
                if let Some(server) = server {
                    server.close().await;
                }
            })
        }),
    }
}

/// Starts nothing: a server starts with the first session that needs one.
pub fn make_open_code_sessions(
    flavor: &OpenCodeFlavor,
    input: &ProviderDriverCreateInput<OpenCodeSettings>,
    env: OpenCodeSessionsEnv,
) -> OpenCodeSessions {
    let services = env.adapter;
    let runtime = Arc::clone(&services.runtime);
    let cwd = services.host.cwd.clone();
    let environment = Arc::new(merge_provider_instance_environment(
        Some(&provider_instance_variables(&input.environment)),
        &services.host_environment,
        &services.home,
        &services.platform,
    ));
    let settings = effective_config(input, &services.home);
    let password = settings
        .server_password
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let run_command = run_command_of(Arc::clone(&runtime));
    let probe = RuntimeProbe {
        state: Default::default(),
        known: env.known_runtime,
        run_command: Arc::clone(&run_command),
        http_get: env.http_get,
        binary_path: settings.binary_path.clone(),
        server_url: settings.server_url.clone(),
        server_password: password.clone(),
        environment: Arc::clone(&environment),
    };
    let gateway =
        make_open_code_gateway_source(&input.instance_id, services.gateway_access.clone());
    // Sessions, text generation and status probes share one pooled 1.x `serve`.
    let server_owner = Arc::new(make_open_code_server_owner(
        Arc::clone(&runtime),
        OpenCodeServerOwnerInput {
            binary_path: settings.binary_path.clone(),
            directory: cwd.clone(),
            server_password: (!password.is_empty()).then(|| password.clone()),
            environment: Some(process_env(&environment)),
            prepare_environment: Some(prepare_with(
                Arc::clone(&gateway),
                flavor.prepare_environment.clone(),
            )),
            environment_key: Some(environment_key_with(
                Arc::clone(&gateway),
                flavor.environment_key.clone(),
            )),
            verify: None,
        },
    ));
    let v1: Arc<dyn ProviderAdapterV2> = Arc::new(create_open_code_adapter_v2(
        flavor.clone(),
        &ProviderDriverCreateInput {
            config: settings.clone(),
            ..input.clone()
        },
        &OpenCodeAdapterV2DriverServices {
            server_owner: Some(Arc::clone(&server_owner)),
            ..services.clone()
        },
    ));
    let random = Arc::clone(&runtime.random_bytes);
    let open_code2 = Arc::new(OpenCode2Server::make(
        OpenCode2ServerInput {
            binary_path: settings.binary_path.clone(),
            server_url: settings.server_url.clone(),
            server_password: password,
            directory: cwd,
            environment: process_env(&environment),
            prepare_environment: Some(prepare_with(Arc::clone(&gateway), None)),
            environment_key: Some(environment_key_with(Arc::clone(&gateway), None)),
        },
        env.open_code2_client,
        &(Arc::new(move |bytes: &mut [u8]| {
            let filled = random(bytes.len());
            for (slot, byte) in bytes.iter_mut().zip(filled) {
                *slot = byte;
            }
        }) as _),
        open_code2_runtime(&runtime),
    ));
    let v2: Arc<dyn ProviderAdapterV2> = match &env.open_code2_adapter {
        Some(make) => make(&input.instance_id, Arc::clone(&open_code2)),
        None => Arc::new(
            make_open_code2_adapter_v2(
                &input.instance_id,
                OpenCode2AdapterServices {
                    server: Arc::clone(&open_code2),
                    id_allocator: env.id_allocator,
                    host: services.host,
                    mcp_sessions: services.mcp_sessions,
                    continuation_requests: services.continuation_requests,
                    gateway: services.gateway_access,
                    log_warning: services.log_warning,
                    stat: file_stat(),
                    timeouts: OpenCode2Timeouts::default(),
                },
            )
            .with_log_info(env.log_info),
        ),
    };
    let adapter: Arc<dyn ProviderAdapterV2> = Arc::new(SelectedAdapter {
        instance_id: input.instance_id.clone(),
        probe: probe.clone(),
        v1,
        v2,
    });
    OpenCodeSessions {
        adapter,
        server_owner,
        open_code2,
        settings,
        environment,
        run_command,
        probe,
        gateway,
    }
}
