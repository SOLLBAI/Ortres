//! The `kilo serve` instances of the ACP Registry (`kiloServe.ts`) as sessions of this process:
//! the 1.x OpenCode adapter over one server per instance. Node keeps their status, model list and
//! text generation, with a server of its own that only creates and deletes its title sessions.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::{BoxFuture, join_all};
use ortres_provider::provider_acp::server_adapter::AcpCallback;
use ortres_provider::provider_acp::server_adapter::acp_driver_services::provider_instance_variables;
use ortres_provider::provider_acp::server_adapter::acp_session_scope::lock;
use ortres_provider::provider_acp::server_native_logging::NativeEventWrite;
use ortres_provider::provider_acp_registry::server_kilo_serve::{
    PostJsonFn, kilo_serve_flavor, kilo_serve_input,
};
use ortres_provider::provider_core::server_driver::ProviderDriverCreateInput;
use ortres_provider::provider_core::server_id_allocator::IdAllocatorV2;
use ortres_provider::provider_core::server_instance_environment::merge_provider_instance_environment;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2;
use ortres_provider::provider_core::server_provider_continuation_requests::{
    self, ProviderContinuationRequest, ProviderContinuationRequests,
};
use ortres_provider::provider_core::server_provider_host::ProviderHostPaths;
use ortres_provider::provider_opencode::server_adapter::input_provider_session_id::{
    OpenCodeAdapterV2DriverServices, create_open_code_adapter_v2,
};
use ortres_provider::provider_opencode::server_adapter::task_session_id::{
    OpenCodeProviderHost, make_open_code_server_owner,
};
use ortres_provider::provider_opencode::server_open_code_runtime::resolve_open_code_variant::{
    ChildProcessCommand, ChildProcessHandle, ChildProcessSpawner, HostChildProcessSpawner,
    OpenCodeRuntime, host_resolve_spawn_command,
};
use ortres_provider::provider_opencode::server_open_code_runtime::squashed;
use ortres_provider::provider_opencode::server_open_code_sdk_client::create_opencode_client;
use ortres_provider::provider_opencode::server_open_code_server_ledger::{self, MakeInput};
use ortres_provider::provider_opencode::server_open_code_server_owner::{
    OpenCodeServerOwner, OpenCodeServerOwnerInput, PrepareEnvironment,
};
use ortres_provider::server_acp_session_runtime::spawn::{AcpProcessHost, AcpProcessWatch};
use ortres_provider::server_mcp_provider_sessions::McpProviderSessions;
use ortres_provider::settings::AcpRegistrySettings;
use ortres_shared::agent_scope::AgentScopeShape;
use ortres_shared::host_process::{RepairedEnvironment, repaired_environment};
use serde_json::Value;
use tokio::sync::OnceCell;
use tokio::task::AbortHandle;

type Instance = ProviderDriverCreateInput<AcpRegistrySettings>;

/// How this process starts `kilo serve`.
#[derive(Clone)]
pub struct KiloProcess {
    pub spawner: Arc<dyn ChildProcessSpawner>,
    /// Told of each process's pid, so that a killed ortresd leaves none behind.
    pub watch: Option<AcpProcessWatch>,
    pub agent_scope: Arc<dyn AgentScopeShape>,
    pub platform: String,
    pub home_directory: String,
    pub environment: HashMap<String, String>,
    /// What Node sent after it repaired its environment; read at each server start.
    pub repaired: &'static RepairedEnvironment,
}

impl KiloProcess {
    pub fn live(process: &AcpProcessHost) -> Self {
        Self {
            spawner: Arc::new(HostChildProcessSpawner),
            watch: process.process_watch.clone(),
            agent_scope: Arc::clone(&process.agent_scope),
            platform: process.platform.clone(),
            home_directory: process.home_directory.clone(),
            environment: process.environment.clone(),
            repaired: repaired_environment(),
        }
    }

    /// OpenCode over these processes. `state_dir` keeps the record of its servers.
    pub(crate) async fn runtime(&self, state_dir: String) -> Arc<OpenCodeRuntime> {
        let ledger = server_open_code_server_ledger::layer(&MakeInput {
            state_dir,
            owner_pid: None,
        })
        .await;
        let spawner: Arc<dyn ChildProcessSpawner> = match &self.watch {
            Some(watch) => Arc::new(Watched {
                spawner: Arc::clone(&self.spawner),
                watch: Arc::clone(watch),
            }),
            None => Arc::clone(&self.spawner),
        };
        Arc::new(squashed::layer(
            spawner,
            ledger,
            Arc::clone(&self.agent_scope),
            host_resolve_spawn_command(),
            Arc::new(|config| create_opencode_client(&config)),
        ))
    }
}

struct Watched {
    spawner: Arc<dyn ChildProcessSpawner>,
    watch: AcpProcessWatch,
}

impl ChildProcessSpawner for Watched {
    fn spawn(
        &self,
        command: ChildProcessCommand,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, String>> {
        let spawned = self.spawner.spawn(command);
        let watch = Arc::clone(&self.watch);
        async move {
            let child = spawned.await?;
            if let Ok(pid) = u32::try_from(child.pid())
                && pid != 0
            {
                let watched = watch(pid);
                let exit = child.exit_code();
                tokio::spawn(async move {
                    // Whatever the outcome, the process is gone.
                    let _ = exit.await;
                    drop(watched);
                });
            }
            Ok(child)
        }
        .boxed()
    }
}

/// The names an instance sets itself. Node sends its own environment first and the instance's
/// after it, so a name that comes twice has the user's value last. On Windows `Path` and `PATH`
/// are one name, written as `merge_provider_instance_environment` writes it.
fn set_by_instance(environment: &[Value], platform: &str) -> HashMap<String, String> {
    let fold = |name: &str| {
        if platform == "win32" {
            name.to_uppercase()
        } else {
            name.to_owned()
        }
    };
    let mut seen = HashMap::<String, usize>::new();
    for name in environment
        .iter()
        .filter_map(|entry| entry["name"].as_str())
    {
        *seen.entry(fold(name)).or_default() += 1;
    }
    environment
        .iter()
        .filter_map(|entry| {
            let (name, value) = (entry["name"].as_str()?, entry["value"].as_str()?);
            let name = fold(name);
            (seen.get(&name) > Some(&1)).then(|| (name, value.to_owned()))
        })
        .collect()
}

/// The instance without what only names it, which its adapter and server never read.
fn without_labels(instance: &Instance) -> Instance {
    Instance {
        display_name: None,
        accent_color: None,
        ..instance.clone()
    }
}

/// The flavor's preparation over the environment as Node has it now.
fn with_repaired_environment(
    prepare: Option<PrepareEnvironment>,
    repaired: &'static RepairedEnvironment,
    own: HashMap<String, String>,
    windows: bool,
) -> PrepareEnvironment {
    Arc::new(move |environment| {
        let mut environment = repaired.merged(environment);
        if windows {
            environment.retain(|name, _| !own.keys().any(|own| own.eq_ignore_ascii_case(name)));
        }
        environment.extend(
            own.iter()
                .map(|(name, value)| (name.clone(), Some(value.clone()))),
        );
        match &prepare {
            Some(prepare) => prepare(environment),
            None => {
                let release: Box<dyn Fn() + Send + Sync> = Box::new(|| {});
                Box::pin(std::future::ready((environment, release)))
            }
        }
    })
}

pub(crate) fn post_json() -> PostJsonFn {
    // The server is this machine's, and the request carries its password.
    let client = reqwest::Client::builder()
        .no_proxy()
        .read_timeout(Duration::from_secs(300))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new());
    Arc::new(move |url, headers, body| {
        let mut request = client
            .post(url)
            .header("content-type", "application/json")
            .body(body);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        async move {
            let response = request.send().await.map_err(|error| error.to_string())?;
            Ok(response.status().as_u16())
        }
        .boxed()
    })
}

type OpenCodeLogger =
    Arc<dyn Fn(Value, String) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

pub(crate) fn open_code_logger(write: NativeEventWrite) -> OpenCodeLogger {
    Arc::new(move |event, thread_id| {
        let written = write(event, thread_id);
        async move { written.await.map_err(|error| error.to_string()) }.boxed()
    })
}

/// What the ACP Registry host shares with these adapters.
pub struct KiloServeHostInput {
    pub paths: ProviderHostPaths,
    pub id_allocator: IdAllocatorV2,
    pub mcp_sessions: McpProviderSessions,
    pub continuation_requests: AcpCallback<ProviderContinuationRequest>,
    pub native_events: Option<NativeEventWrite>,
    pub host: OpenCodeProviderHost,
    pub process: KiloProcess,
}

struct Kilo {
    instance: Instance,
    adapter: Arc<dyn ProviderAdapterV2>,
}

pub struct KiloServeHost {
    input: KiloServeHostInput,
    /// The queue of the adapters and the task that empties it, which ends with this host.
    continuations: OnceCell<(ProviderContinuationRequests, AbortHandle)>,
    runtime: OnceCell<Arc<OpenCodeRuntime>>,
    instances: tokio::sync::Mutex<HashMap<String, Kilo>>,
    owners: Mutex<Vec<Weak<OpenCodeServerOwner>>>,
}

/// The server owners of this process, for its end.
static OWNERS: Mutex<Vec<Weak<OpenCodeServerOwner>>> = Mutex::new(Vec::new());

async fn close(owners: Vec<Weak<OpenCodeServerOwner>>) {
    let owners: Vec<_> = owners.iter().filter_map(Weak::upgrade).collect();
    join_all(owners.iter().map(|owner| owner.close_owner())).await;
}

fn remember(owners: &Mutex<Vec<Weak<OpenCodeServerOwner>>>, owner: &Arc<OpenCodeServerOwner>) {
    let mut owners = lock(owners);
    owners.retain(|owner| owner.strong_count() > 0);
    owners.push(Arc::downgrade(owner));
}

/// Has `close_all` stop the servers of `owner`.
pub(crate) fn close_at_exit(owner: &Arc<OpenCodeServerOwner>) {
    remember(&OWNERS, owner);
}

/// Stops every OpenCode and `kilo serve` server of this process. Call it after their sessions have ended.
pub async fn close_all() {
    let owners = lock(&OWNERS).clone();
    close(owners).await;
}

impl Drop for KiloServeHost {
    fn drop(&mut self) {
        if let Some((_, taking)) = self.continuations.get() {
            taking.abort();
        }
    }
}

impl KiloServeHost {
    pub fn new(input: KiloServeHostInput) -> Self {
        Self {
            input,
            continuations: OnceCell::new(),
            runtime: OnceCell::new(),
            instances: tokio::sync::Mutex::default(),
            owners: Mutex::default(),
        }
    }

    /// The adapter of an instance. Other settings make a new one with a server of its own, and the
    /// old server stops with the last session of the old one.
    pub async fn adapter(&self, instance: &Instance) -> Result<Arc<dyn ProviderAdapterV2>, String> {
        let mut instances = self.instances.lock().await;
        if let Some(kilo) = instances.get(&instance.instance_id)
            && without_labels(&kilo.instance) == without_labels(instance)
        {
            return Ok(Arc::clone(&kilo.adapter));
        }
        let adapter = self.make(instance).await?;
        let kilo = Kilo {
            instance: instance.clone(),
            adapter: Arc::clone(&adapter),
        };
        instances.insert(instance.instance_id.clone(), kilo);
        Ok(adapter)
    }

    /// Stops the servers of this host.
    #[cfg(test)]
    pub async fn close(&self) {
        let owners = lock(&self.owners).clone();
        close(owners).await;
    }

    async fn runtime(&self) -> Arc<OpenCodeRuntime> {
        let state_dir = self.input.paths.state_dir.clone();
        self.runtime
            .get_or_init(|| self.input.process.runtime(state_dir))
            .await
            .clone()
    }

    async fn continuations(&self) -> ProviderContinuationRequests {
        let offer = Arc::clone(&self.input.continuation_requests);
        self.continuations
            .get_or_init(|| async {
                let requests = server_provider_continuation_requests::layer();
                let taken = requests.clone();
                let taking = tokio::spawn(async move {
                    loop {
                        offer(taken.take().await).await;
                    }
                });
                (requests, taking.abort_handle())
            })
            .await
            .0
            .clone()
    }

    async fn make(&self, instance: &Instance) -> Result<Arc<dyn ProviderAdapterV2>, String> {
        let process = &self.input.process;
        let flavor = kilo_serve_flavor(
            instance,
            &self.input.paths.provider_status_cache_dir,
            &self.input.host.cwd,
            post_json(),
        );
        let input = kilo_serve_input(instance.clone()).map_err(|error| error.detail)?;
        let environment = merge_provider_instance_environment(
            Some(&provider_instance_variables(&instance.environment)),
            &process.environment,
            &process.home_directory,
            &process.platform,
        );
        let runtime = self.runtime().await;
        let prepare = with_repaired_environment(
            flavor.prepare_environment.clone(),
            process.repaired,
            set_by_instance(&instance.environment, &process.platform),
            process.platform == "win32",
        );
        let owner = Arc::new(make_open_code_server_owner(
            Arc::clone(&runtime),
            OpenCodeServerOwnerInput {
                binary_path: ortres_paths::expand_home_path(
                    &input.config.binary_path,
                    &process.home_directory,
                ),
                directory: self.input.host.cwd.clone(),
                server_password: None,
                environment: Some(
                    environment
                        .into_iter()
                        .map(|(name, value)| (name, Some(value)))
                        .collect(),
                ),
                prepare_environment: Some(prepare),
                environment_key: flavor.environment_key.clone(),
                verify: None,
            },
        ));
        remember(&self.owners, &owner);
        close_at_exit(&owner);
        let services = OpenCodeAdapterV2DriverServices {
            runtime,
            id_allocator: Arc::new(self.input.id_allocator.clone()),
            host: self.input.host.clone(),
            mcp_sessions: self.input.mcp_sessions.clone(),
            continuation_requests: self.continuations().await,
            log_warning: Arc::new(|message, annotations| {
                tracing::warn!(%annotations, "{message}");
            }),
            native_event_logger: self.input.native_events.clone().map(open_code_logger),
            gateway_access: None,
            server_owner: Some(owner),
            host_environment: process.environment.clone(),
            home: process.home_directory.clone(),
            platform: process.platform.clone(),
        };
        Ok(Arc::new(create_open_code_adapter_v2(
            flavor, &input, &services,
        )))
    }
}

#[cfg(test)]
#[path = "kilo_serve_host_tests.rs"]
mod tests;
