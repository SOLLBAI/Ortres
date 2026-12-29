//! OpenCode, Kiro, Grok, fx, Pi, OMP, Cursor, Muse and Antigravity for the threads ortresd runs.
//! Node keeps their instances, statuses and text generation, so only their sessions start here
//! (`OrtresdProviderInstances.ts`).

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use futures::FutureExt as _;
use futures::future::{BoxFuture, ready};
use ortres_provider::kiro_cli::kiro_default_model_id;
use ortres_provider::provider_acp::server_adapter::acp_driver_services::AcpDriverServices;
use ortres_provider::provider_core::server_adapter_driver::decode_config;
use ortres_provider::provider_core::server_compatibility::ProviderCompatibilityLookup;
use ortres_provider::provider_core::server_driver::ProviderDriverCreateInput;
use ortres_provider::provider_core::server_id_allocator::IdAllocatorV2;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2;
use ortres_provider::provider_core::server_provider_continuation_requests::ProviderContinuationRequests;
use ortres_provider::provider_core::server_snapshot_probe::ProbeCommands;
use ortres_provider::provider_fx::server_adapter::create_fx_adapter_v2;
use ortres_provider::provider_fx::server_status::read_fx_default_choice;
use ortres_provider::provider_fx::settings::FxSettings;
use ortres_provider::provider_grok::server_adapter::make_grok_acp_adapter_flavor::create_grok_adapter_v2;
use ortres_provider::provider_grok::settings::GrokSettings;
use ortres_provider::provider_kiro::server_adapter::apply_kiro_agent::create_kiro_adapter_v2;
use ortres_provider::provider_kiro::settings::KiroSettings;
use ortres_provider::provider_noname::server_adapter::create_no_name_adapter_v2;
use ortres_provider::provider_noname::server_status::NONAME_DRIVER_KIND;
use ortres_provider::provider_noname::settings::NoNameSettings;
use ortres_provider::provider_omp::server::{OMP_FLAVOR, decode_omp_settings};
use ortres_provider::provider_opencode::server_adapter::active_open_code_turn::OPENCODE_FLAVOR;
use ortres_provider::provider_opencode::server_adapter::input_provider_session_id::OpenCodeAdapterV2DriverServices;
use ortres_provider::provider_opencode::server_adapter::task_session_id::OpenCodeProviderHost;
use ortres_provider::provider_opencode::server_driver::{
    OpenCodeSessionsEnv, make_open_code_sessions,
};
use ortres_provider::provider_opencode::server_open_code_runtime::resolve_open_code_variant::{
    OpenCodeRuntime, RunOpenCodeCommandInput,
};
use ortres_provider::provider_opencode::server_v2_open_code2_client::{
    OpenCode2Client, reqwest_http,
};
use ortres_provider::provider_opencode::server_version_probe::{
    HttpGetFn, ProbedOpenCode, classify_open_code_cli_version, is_kilo_command_path,
};
use ortres_provider::provider_pi::server_adapter::rpiv_decoded::{
    PiAdapterV2DriverEnv, create_pi_adapter_v2,
};
use ortres_provider::provider_pi::server_adapter::{PiAdapterServices, PiProviderHost, PiTimeouts};
use ortres_provider::provider_pi::server_flavor::{PI_FLAVOR, PiFlavor};
use ortres_provider::provider_pi::settings::PiSettings;
use ortres_provider::server_status::{CommandResult, SpawnAndCollectFn};
use ortres_shared::shell::resolve_command_path::{SpawnCommandOptions, resolve_spawn_command};
use serde_json::Value;
use tokio::sync::{Mutex, OnceCell};

use super::node_antigravity::make_antigravity;
use super::node_cursor::{CursorRunner, make_cursor, make_runner};
use super::node_instances::{KnownInstances, MakeAdapter};
use super::node_muse::{MuseWorkers, make_muse, make_workers};
use crate::acp_registry_host::kilo_serve_host::{KiloProcess, close_at_exit, open_code_logger};
use crate::acp_registry_host::open_code_host;
use crate::node_calls::NodeCalls;
use crate::preview::port_scanner::discovery::PortDiscovery;
use crate::provider::built_in_drivers::open_code_settings_from_decoded;
use crate::provider::codex_adapter_v2::node_host::node_gateway_access;

/// `MAX_PROBE_OUTPUT_BYTES` of `snapshotProbe.ts`.
const MAX_COMMAND_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

pub struct NodeDriversInput {
    pub node: Arc<NodeCalls>,
    pub ports: Arc<PortDiscovery>,
    /// The services of the ACP Registry's agents, which run in this process too.
    pub acp: AcpDriverServices,
    pub process: KiloProcess,
    pub instances: KnownInstances,
    /// The queue that the continuation worker takes from.
    pub continuation_requests: ProviderContinuationRequests,
    pub compatibility: Arc<ProviderCompatibilityLookup>,
    pub id_allocator: Arc<IdAllocatorV2>,
}

pub fn make_adapters(input: NodeDriversInput) -> Vec<(String, MakeAdapter)> {
    let answers_here = input.node.answers_here();
    let shared = Arc::new(Shared {
        input,
        runtime: OnceCell::new(),
        cursor: OnceLock::new(),
        muse: OnceLock::new(),
    });
    let driver = |kind: &str, make: fn(Arc<Shared>, Input) -> Made| {
        let shared = Arc::clone(&shared);
        let make = kept(move |input| make(Arc::clone(&shared), input));
        (kind.to_owned(), make)
    };
    let mut made = vec![
        driver("opencode", |shared, input| open_code(shared, input).boxed()),
        driver("kiro", |shared, input| make_kiro(shared, input).boxed()),
        driver("grok", |shared, input| make_grok(shared, input).boxed()),
        driver("fx", |shared, input| make_fx(shared, input).boxed()),
        driver("pi", |shared, input| {
            ready(make_pi(
                &shared,
                input,
                &PI_FLAVOR,
                decode_config::<PiSettings>,
            ))
            .boxed()
        }),
        driver("omp", |shared, input| {
            ready(make_pi(&shared, input, &OMP_FLAVOR, decode_omp_settings)).boxed()
        }),
        driver("cursor", |shared, input| {
            let runner = shared.cursor.get_or_init(|| make_runner(&shared.input));
            ready(Ok(make_cursor(&shared.input, Arc::clone(runner), input))).boxed()
        }),
        driver("muse", |shared, input| {
            let workers = shared.muse.get_or_init(|| make_workers(&shared.input));
            let input = with_config(input, decode_config);
            ready(input.map(|input| make_muse(&shared.input, workers, input))).boxed()
        }),
        driver("antigravity", |shared, input| {
            async move { make_antigravity(&shared.input, input.instance_id).await }.boxed()
        }),
    ];
    // Node keeps the threads while a No Name instance is on, and does not send how to start one.
    if answers_here {
        made.push(driver(NONAME_DRIVER_KIND, |shared, input| {
            make_no_name(shared, input).boxed()
        }));
    }
    made
}

struct Shared {
    input: NodeDriversInput,
    runtime: OnceCell<Arc<OpenCodeRuntime>>,
    cursor: OnceLock<CursorRunner>,
    muse: OnceLock<Arc<MuseWorkers>>,
}

impl Shared {
    /// One for all instances: it only starts processes and records them.
    async fn runtime(&self) -> Arc<OpenCodeRuntime> {
        let state_dir = self.input.acp.adapter.paths.state_dir.clone();
        let made = self
            .runtime
            .get_or_init(|| self.input.process.runtime(state_dir));
        made.await.clone()
    }
}

type Input = ProviderDriverCreateInput<Value>;
type Adapter = Arc<dyn ProviderAdapterV2>;
type Made = BoxFuture<'static, Result<Adapter, String>>;

/// Keeps each adapter for as long as its input is the same.
fn kept(make: impl Fn(Input) -> Made + Send + Sync + 'static) -> MakeAdapter {
    let make = Arc::new(make);
    let kept = Arc::<Mutex<HashMap<String, (Input, Adapter)>>>::default();
    Arc::new(move |input| {
        let (make, kept) = (Arc::clone(&make), Arc::clone(&kept));
        async move {
            let mut kept = kept.lock().await;
            if let Some((made_from, adapter)) = kept.get(&input.instance_id)
                && *made_from == input
            {
                return Ok(Arc::clone(adapter));
            }
            let adapter = make(input.clone()).await?;
            kept.insert(input.instance_id.clone(), (input, Arc::clone(&adapter)));
            Ok(adapter)
        }
        .boxed()
    })
}

/// The parse error is dropped: it can quote the settings.
fn with_config<Config>(
    input: Input,
    decode: impl FnOnce(&Value) -> Result<Config, String>,
) -> Result<ProviderDriverCreateInput<Config>, String> {
    let config = decode(&input.config)
        .map_err(|_| "The settings of this provider cannot be read.".to_owned())?;
    Ok(ProviderDriverCreateInput {
        instance_id: input.instance_id,
        display_name: input.display_name,
        accent_color: input.accent_color,
        environment: input.environment,
        enabled: input.enabled,
        config,
        inference_server_id: input.inference_server_id,
    })
}

async fn make_kiro(shared: Arc<Shared>, input: Input) -> Result<Adapter, String> {
    let services = &shared.input.acp;
    let mut input = with_config::<KiroSettings>(input, decode_config)?;
    input.config.binary_path =
        ortres_paths::expand_home_path(&input.config.binary_path, &services.home);
    // "Kiro default" is the default that Node's status check read from Kiro's model list.
    let (instances, id) = (shared.input.instances.clone(), input.instance_id.clone());
    let default_model = Arc::new(move || {
        let status = instances.status(&id).unwrap_or_default();
        let models = status["models"].as_array().map_or(&[][..], Vec::as_slice);
        ready(kiro_default_model_id(models)).boxed()
    });
    Ok(Arc::new(
        create_kiro_adapter_v2(&input, default_model, services).await,
    ))
}

async fn make_no_name(shared: Arc<Shared>, input: Input) -> Result<Adapter, String> {
    let input = with_config::<NoNameSettings>(input, decode_config)?;
    Ok(Arc::new(
        create_no_name_adapter_v2(&input, &shared.input.acp).await,
    ))
}

async fn make_grok(shared: Arc<Shared>, input: Input) -> Result<Adapter, String> {
    let services = &shared.input.acp;
    let mut input = with_config::<GrokSettings>(input, decode_config)?;
    input.config.binary_path =
        ortres_paths::expand_home_path(&input.config.binary_path, &services.home);
    let continuation_requests = shared.input.continuation_requests.clone();
    let offer = Arc::new(move |request| {
        continuation_requests.offer(request);
        ready(()).boxed()
    });
    let commands = commands(shared.runtime().await);
    Ok(Arc::new(
        create_grok_adapter_v2(&input, services, offer, commands).await,
    ))
}

async fn make_fx(shared: Arc<Shared>, input: Input) -> Result<Adapter, String> {
    let services = &shared.input.acp;
    let mut input = with_config::<FxSettings>(input, decode_config)?;
    input.config.binary_path =
        ortres_paths::expand_home_path(&input.config.binary_path, &services.home);
    let commands = ProbeCommands {
        spawn_and_collect: commands(shared.runtime().await),
        sleep: Arc::new(|duration| tokio::time::sleep(duration).boxed()),
    };
    let settings = input.config.clone();
    let environment = Arc::new(services.merge_environment(&input.environment));
    // "Default" is what fx itself would start on in the thread's folder.
    let default_choice = Arc::new(move |cwd: String| {
        let (commands, settings) = (commands.clone(), settings.clone());
        let environment = Arc::clone(&environment);
        async move { read_fx_default_choice(&commands, &settings, &environment, &cwd).await }
            .boxed()
    });
    Ok(Arc::new(
        create_fx_adapter_v2(&input, default_choice, services).await,
    ))
}

fn make_pi(
    shared: &Shared,
    input: Input,
    flavor: &PiFlavor,
    decode: impl FnOnce(&Value) -> Result<PiSettings, String>,
) -> Result<Adapter, String> {
    let NodeDriversInput {
        node,
        ports,
        acp,
        process,
        continuation_requests,
        ..
    } = &shared.input;
    let input = with_config(input, decode)?;
    let host = open_code_host(&acp.adapter.paths);
    let ports = Arc::clone(ports);
    let env = PiAdapterV2DriverEnv {
        adapter: PiAdapterServices {
            resolve_spawn: Arc::new(|command, args, environment| {
                let options = SpawnCommandOptions {
                    env: Some(environment),
                    extend_env: None,
                    bypass_npm_shim: None,
                };
                Ok(resolve_spawn_command(&command, &args, &options))
            }),
            agent_scope: Arc::clone(&process.agent_scope),
            host: PiProviderHost {
                cwd: host.cwd,
                provider_status_cache_dir: acp.adapter.paths.provider_status_cache_dir.clone(),
                resolve_attachment_path: host.resolve_attachment_path,
                resolve_extracted_text_path: host.resolve_extracted_text_path,
                track_agent: Some(Arc::new(move || {
                    let agent = ports.track_agent();
                    Box::new(move || drop(agent))
                })),
            },
            mcp_sessions: acp.adapter.mcp_sessions.clone(),
            log_warning: Arc::new(|message, annotations| {
                tracing::warn!(%annotations, "{message}");
            }),
            timeouts: PiTimeouts::default(),
        },
        continuation_requests: continuation_requests.clone(),
        gateway_access: Some(node_gateway_access(node)),
        host_environment: process.environment.clone(),
        home: process.home_directory.clone(),
    };
    Ok(create_pi_adapter_v2(flavor, &input, &env))
}

/// `spawnAndCollect` over `resolveSpawnCommand`, as OpenCode's own commands run.
fn commands(runtime: Arc<OpenCodeRuntime>) -> SpawnAndCollectFn {
    Arc::new(move |binary_path, args, environment, cwd| {
        let runtime = Arc::clone(&runtime);
        async move {
            let environment = environment.into_iter();
            let command = RunOpenCodeCommandInput {
                binary_path,
                args,
                environment: Some(
                    environment
                        .map(|(name, value)| (name, Some(value)))
                        .collect(),
                ),
                cwd,
            };
            let ended = runtime.run_open_code_command(&command).await;
            let ended = ended.map_err(|error| error.detail)?;
            if ended.stdout.len().max(ended.stderr.len()) > MAX_COMMAND_OUTPUT_BYTES {
                return Err("The command printed too much.".to_owned());
            }
            Ok(CommandResult {
                stdout: ended.stdout,
                stderr: ended.stderr,
                code: ended.code,
            })
        }
        .boxed()
    })
}

async fn open_code(shared: Arc<Shared>, input: Input) -> Result<Adapter, String> {
    let replaced = shared.input.instances.replaced(input.clone());
    let input = with_config(input, open_code_settings_from_decoded)?;
    let NodeDriversInput {
        acp,
        process,
        instances,
        continuation_requests,
        compatibility,
        id_allocator,
        ..
    } = &shared.input;
    let (instances, id) = (instances.clone(), input.instance_id.clone());
    let is_kilo = is_kilo_command_path(&input.config.binary_path);
    let known_runtime = move || known_runtime(&instances.status(&id)?, is_kilo);
    // The server is this machine's or the user's own, and the request carries its password.
    let client = ortres_provider::outbound_client::trusting(reqwest::Client::builder())
        .no_proxy()
        .build();
    let client = client.map_err(|_| "OpenCode's HTTP client could not start.".to_owned())?;
    let sessions = make_open_code_sessions(
        &OPENCODE_FLAVOR,
        &input,
        OpenCodeSessionsEnv {
            adapter: OpenCodeAdapterV2DriverServices {
                runtime: shared.runtime().await,
                id_allocator: Arc::clone(id_allocator),
                host: OpenCodeProviderHost {
                    compatibility: Arc::clone(compatibility),
                    ..open_code_host(&acp.adapter.paths)
                },
                mcp_sessions: acp.adapter.mcp_sessions.clone(),
                continuation_requests: continuation_requests.clone(),
                log_warning: Arc::new(|message, annotations| {
                    tracing::warn!(%annotations, "{message}");
                }),
                native_event_logger: acp.native_events.clone().map(open_code_logger),
                gateway_access: Some(node_gateway_access(&shared.input.node)),
                server_owner: None,
                host_environment: process.environment.clone(),
                home: process.home_directory.clone(),
                platform: process.platform.clone(),
            },
            http_get: http_get(client.clone()),
            open_code2_client: OpenCode2Client::make(reqwest_http(client)),
            id_allocator: Arc::clone(id_allocator),
            log_info: Arc::new(|message, annotations| {
                tracing::info!(%annotations, "{message}");
            }),
            open_code2_adapter: None,
            known_runtime: Some(Arc::new(known_runtime)),
        },
    );
    close_at_exit(&sessions.server_owner);
    if let Some(owner) = sessions.open_code2.owner() {
        close_at_exit(owner);
    }
    // In Node the servers end with the scope of their instance; the open sessions go on.
    let (server_owner, open_code2) = (sessions.server_owner, sessions.open_code2);
    tokio::spawn(async move {
        replaced.await;
        server_owner.stop_server().await;
        if let Some(owner) = open_code2.owner() {
            owner.stop_server().await;
        }
    });
    Ok(sessions.adapter)
}

/// The version of Node's last status check, which reads it the way the probe here does.
fn known_runtime(status: &Value, is_kilo: bool) -> Option<ProbedOpenCode> {
    let mut probed = classify_open_code_cli_version(status["version"].as_str()?)?;
    if is_kilo {
        probed.generation = "v1".to_owned();
    }
    Some(probed)
}

pub(crate) fn http_get(client: reqwest::Client) -> HttpGetFn {
    Arc::new(move |url, authorization| {
        let mut request = client.get(url);
        if let Some(authorization) = authorization {
            request = request.header("authorization", authorization);
        }
        Box::pin(async move {
            let failed = |error: reqwest::Error| error.without_url().to_string();
            let response = request.send().await.map_err(failed)?;
            let status = response.status().as_u16();
            let content_type = response.headers().get("content-type");
            let content_type = content_type.and_then(|value| Some(value.to_str().ok()?.to_owned()));
            let body = response.text().await.map_err(failed)?;
            Ok((status, content_type, body))
        })
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn generation(status: Value, is_kilo: bool) -> Option<String> {
        known_runtime(&status, is_kilo).map(|probed| probed.generation)
    }

    #[test]
    fn reads_the_opencode_generation_from_nodes_status() {
        assert_eq!(generation(json!({ "version": null }), false), None);
        assert_eq!(
            generation(json!({ "version": "1.18.32" }), false).as_deref(),
            Some("v1")
        );
        assert_eq!(
            generation(json!({ "version": "2.2.5" }), false).as_deref(),
            Some("v2")
        );
        assert_eq!(
            generation(json!({ "version": "7.1.0" }), true).as_deref(),
            Some("v1")
        );
    }
}
