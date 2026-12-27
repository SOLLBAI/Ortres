//! `driver.ts` lines 458–875: the OpenCode 2 catalog and workspace reads, text generation, usage
//! limits, the status check and the snapshot.

use std::collections::{HashMap, HashSet};
use std::path::{Component, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt};
use ortres_types::server::ServerProvider;
use serde_json::{Map, Value, json};
use tokio::sync::watch;
use tokio::task::{AbortHandle, JoinSet};

use super::{
    OpenCodeDriverEnv, RuntimeProbe, SelectedAdapter, is_local_open_code_server_url, is_v2,
    open_code_update_for, provider_probe_environment, run_command_of,
};
use crate::provider_acp::server_adapter::acp_driver_services::provider_instance_variables;
use crate::provider_core::server_compatibility::ProviderCompatibilityLookup;
use crate::provider_core::server_driver::{ProviderDriverCreateInput, ProviderInstance};
use crate::provider_core::server_driver_snapshot::{
    DriverIdentity, DriverSnapshot, DriverSnapshotHooks, DriverSnapshotInput, capabilities,
    make_driver_snapshot_with, manual_only_maintenance, snapshot_json,
};
use crate::provider_core::server_errors::ProviderDriverError;
use crate::provider_core::server_instance_environment::merge_provider_instance_environment;
use crate::provider_core::server_maintenance_resolver::is_win_get_claude_command_path::ResolvedMaintenance;
use crate::provider_core::server_maintenance_resolver::make_cached_provider_maintenance_resolution::{
    enrich_provider_snapshot_with_version_advisory, make_cached_provider_maintenance_resolution,
};
use crate::provider_core::server_maintenance_resolver::npm_prefix::resolve_provider_maintenance_capabilities_effect;
use crate::provider_core::server_maintenance_resolver::{
    ManualOnlyInput, make_manual_only_provider_maintenance_capabilities,
};
use crate::provider_core::server_managed_provider::{EnrichSnapshotInput, RefreshOnInterval};
use crate::provider_core::server_provider_adapter::ProviderAdapterV2;
use crate::provider_core::server_snapshot::ManagedServerProvider;
use crate::provider_core::server_snapshot_probe::Sleep;
use crate::provider_core::server_snapshot_settings::ProviderSnapshotSettings;
use crate::provider_core::server_usage_limits::ServerProviderUsageLimits;
use crate::provider_core::server_text_generation_operations::{
    GitBranchNames, Request, Runner, from_runner,
};
use crate::provider_opencode::server_adapter::active_open_code_turn::OpenCodeFlavor;
use crate::provider_opencode::server_adapter::input_provider_session_id::{
    OpenCodeAdapterV2DriverServices, create_open_code_adapter_v2,
};
use crate::provider_opencode::server_adapter::task_session_id::make_open_code_server_owner;
use crate::provider_opencode::server_gateway::{OpenCodeGatewaySource, open_code_gateway_status_note};
use crate::provider_opencode::server_gateway_source::make_open_code_gateway_source;
use crate::provider_opencode::server_open_code_runtime::OpenCodeRuntimeError;
use crate::provider_opencode::server_open_code_runtime::resolve_open_code_variant::{
    CreateOpenCodeSdkClientInput, OpenCodeRuntime, OpenCodeServerProcess as RunningServer,
    StartOpenCodeServerProcessInput,
};
use crate::provider_opencode::server_open_code_runtime::squashed::{
    ConnectToOpenCodeServerInput,
};
use crate::provider_opencode::server_open_code_runtime_inventory::{
    OpenCodeInventory, SdkCallFn, load_open_code_commands, load_open_code_provider_catalog,
};
use crate::provider_opencode::server_open_code_server_owner::{
    EnvironmentKeyFn, OpenCodeServerOwner, OpenCodeServerOwnerInput, OpenCodeServerProcess,
    PrepareEnvironment, TreeError,
};
use crate::provider_opencode::server_open_code2_catalog::{
    ListModelsFn, ListProvidersFn, OpenCode2Model, load_open_code2_catalog,
    load_open_code2_directory_catalog,
};
use crate::provider_opencode::server_status::check_open_code2::{
    CheckOpenCodeProviderStatusInput, OpenCodeStatusServices,
    check_open_code_provider_status, open_code2_provider_models,
};
use crate::provider_opencode::server_status::open_code_release::{
    ListOpenCode2ModelsFn, make_open_code2_model_loader, make_pending_open_code_provider,
    open_code_commands_to_server_provider_slash_commands, open_code_provider_models,
    open_code_skills_to_server_provider_skills,
};
use crate::provider_opencode::server_v2_adapter::shell::{
    OpenCode2AdapterServices, make as make_open_code2_adapter_v2,
};
use crate::provider_opencode::server_v2_adapter::{OpenCode2Timeouts, file_stat};
use crate::provider_opencode::server_status::read_settled_open_code2_catalog::{
    FollowedDirectory, OpenCode2CatalogWatch, OpenCode2LocationEvent, OpenCode2Workspace,
    OpenCode2WorkspaceCommand, OpenCode2WorkspaceSkill, SubscribeOpenCode2Events,
    follow_open_code2_scans, load_open_code2_workspace, make_open_code2_catalog_watch,
    open_code2_commands_to_server_provider_slash_commands,
    open_code2_skills_to_server_provider_skills, read_settled_open_code2_catalog,
    with_open_code2_catalog,
};
use crate::provider_opencode::server_text_generation::{
    OpenCodeConnectInput, OpenCodeTextGenerationServices, make_open_code_text_generation,
};
use crate::provider_opencode::server_usage_limits::read_open_code_go_usage_limits_with;
use crate::provider_opencode::server_v2_open_code2_client::{
    OpenCode2Api, OpenCode2Events, OpenCode2StreamEvent,
};
use crate::provider_opencode::server_v2_open_code2_server::{
    OpenCode2Connection, OpenCode2Runtime, OpenCode2Server, OpenCode2ServerInput,
};
use crate::provider_opencode::server_v2_open_code2_service::{
    ReplaceOutdatedServiceInput, replace_outdated_service,
};
use crate::provider_opencode::server_v2_text_generation::{
    OpenCode2TextGenerationServices, make as make_open_code2_text_generation, open_code2_calls,
};
use crate::provider_opencode::server_version_probe::{
    OpenCodeRuntimeError as ProbeRuntimeError, is_kilo_command_path, probe_open_code_binary,
    resolve_provider_probe_timeout_ms,
};
use crate::provider_opencode::settings::OpenCodeSettings;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct AbortOnDrop(AbortHandle);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn process_env(environment: &HashMap<String, String>) -> HashMap<String, Option<String>> {
    environment
        .iter()
        .map(|(name, value)| (name.clone(), Some(value.clone())))
        .collect()
}

fn tree_error(error: TreeError<OpenCodeRuntimeError>) -> OpenCodeRuntimeError {
    match error {
        TreeError::Runtime(error) | TreeError::Use(error) => error,
    }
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

/// An external server may not have the host's cwd; without a location it uses its own default.
fn machine_directory(connection: &OpenCode2Connection, cwd: &str) -> Option<String> {
    (!connection.external).then(|| cwd.to_owned())
}

fn list_models(api: &Arc<OpenCode2Api>) -> ListModelsFn {
    let api = Arc::clone(api);
    Arc::new(move |directory| {
        let api = Arc::clone(&api);
        Box::pin(async move {
            api.client
                .model_list(directory.as_deref())
                .await
                .map_err(|error| OpenCodeRuntimeError::new("model.list", error.to_string()))
        })
    })
}

fn list_providers(api: &Arc<OpenCode2Api>) -> ListProvidersFn {
    let api = Arc::clone(api);
    Arc::new(move |directory| {
        let api = Arc::clone(&api);
        Box::pin(async move {
            let providers = api
                .client
                .provider_list(directory.as_deref())
                .await
                .map_err(|error| OpenCodeRuntimeError::new("provider.list", error.to_string()))?;
            Ok(providers
                .iter()
                .filter_map(|provider| {
                    Some((
                        provider["id"].as_str()?.to_owned(),
                        provider["name"].as_str()?.to_owned(),
                    ))
                })
                .collect())
        })
    })
}

/// `loadOpenCode2DirectoryCatalog(client, directory)` as a repeatable read.
fn directory_catalog(api: &Arc<OpenCode2Api>, directory: Option<String>) -> ListOpenCode2ModelsFn {
    let (models, providers) = (list_models(api), list_providers(api));
    Arc::new(move || {
        let (models, providers) = (Arc::clone(&models), Arc::clone(&providers));
        let directory = directory.clone();
        async move {
            load_open_code2_directory_catalog(&models, &providers, directory.as_deref()).await
        }
        .boxed()
    })
}

/// The events of a location, until the stream fails.
fn location_events(events: OpenCode2Events) -> BoxStream<'static, OpenCode2LocationEvent> {
    events
        .take_while(|event| std::future::ready(event.is_ok()))
        .filter_map(|event| {
            std::future::ready(match event {
                Ok(OpenCode2StreamEvent::Protocol(event)) => {
                    event["type"].as_str().map(|kind| OpenCode2LocationEvent {
                        kind: kind.to_owned(),
                        directory: event["location"]["directory"].as_str().map(str::to_owned),
                    })
                }
                _ => None,
            })
        })
        .boxed()
}

fn subscribe(api: &Arc<OpenCode2Api>) -> SubscribeOpenCode2Events {
    let api = Arc::clone(api);
    async move {
        let events = api
            .events()
            .await
            .map_err(|error| OpenCodeRuntimeError::new("event.subscribe", error.to_string()))?;
        Ok(location_events(events).map(|event| event.kind).boxed())
    }
    .boxed()
}

/// Locations whose scan T3 saw end on the current server; a scan is announced only once.
#[derive(Default)]
struct Scans {
    url: String,
    scanned: Arc<Mutex<HashSet<String>>>,
}

/// `path.resolve(cwd)`: OpenCode names a location by its resolved path.
fn resolve_directory(cwd: &str) -> String {
    let absolute = std::path::absolute(cwd).unwrap_or_else(|_| PathBuf::from(cwd));
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            other => resolved.push(other),
        }
    }
    resolved.to_string_lossy().into_owned()
}

/// What the reads of one instance share.
struct Instance {
    flavor: OpenCodeFlavor,
    settings: OpenCodeSettings,
    environment: Arc<HashMap<String, String>>,
    cwd: String,
    instance_id: String,
    runtime: Arc<OpenCodeRuntime>,
    probe: RuntimeProbe,
    server_owner: Arc<OpenCodeServerOwner>,
    open_code2: Arc<OpenCode2Server>,
    catalog_watch: Arc<OpenCode2CatalogWatch>,
    scans: Arc<Mutex<Scans>>,
    sleep: Sleep,
}

impl Instance {
    fn error(&self, detail: String, cause: impl ToString) -> ProviderDriverError {
        ProviderDriverError {
            driver: self.flavor.text.driver.to_owned(),
            instance_id: self.instance_id.clone(),
            detail,
            cause: Some(cause.to_string()),
        }
    }

    fn password(&self) -> Option<String> {
        self.settings
            .server_password
            .as_str()
            .filter(|password| !password.is_empty())
            .map(str::to_owned)
    }

    fn probe_timeout(&self) -> Duration {
        Duration::from_millis(resolve_provider_probe_timeout_ms(
            "opencode",
            10_000,
            &self.environment,
        ))
    }

    async fn list_open_code2_workspace(
        &self,
        cwd: &str,
    ) -> Result<OpenCode2Workspace, OpenCodeRuntimeError> {
        let directory = resolve_directory(cwd);
        self.open_code2
            .with_connection(|connection| async move {
                let seen = {
                    let mut scans = lock(&self.scans);
                    if scans.url != connection.url {
                        *scans = Scans {
                            url: connection.url.clone(),
                            scanned: Arc::default(),
                        };
                    }
                    Arc::clone(&scans.scanned)
                };
                let (scan_ended, mut scanned) = watch::channel(false);
                let scan_ended = Arc::new(scan_ended);
                let events = connection.api.events().await.ok();
                let watched = events.is_some();
                let mut followers = JoinSet::new();
                if let Some(events) = events {
                    let (directory, scan_ended) = (directory.clone(), Arc::clone(&scan_ended));
                    followers.spawn(async move {
                        follow_open_code2_scans(location_events(events), |location| {
                            if location == directory {
                                scan_ended.send_replace(true);
                            }
                            std::future::ready(())
                        })
                        .await;
                    });
                }
                let read = || {
                    let (api, location) = (Arc::clone(&connection.api), directory.clone());
                    async move { read_workspace(&api, &location).await }
                };
                // Without events no scan can be awaited, so trust the first read as before.
                let saw_scan = !watched || lock(&seen).contains(&directory);
                let workspace = load_open_code2_workspace(
                    read,
                    async move {
                        let _ = scanned.wait_for(|ended| *ended).await;
                    },
                    saw_scan,
                    &self.environment,
                    &self.sleep,
                )
                .await?;
                // A location loaded before T3 watched never announces its scan; wait only once.
                lock(&seen).insert(directory.clone());
                Ok(workspace)
            })
            .await
            .map_err(tree_error)
    }

    async fn load_workspace_inventory(
        &self,
        client: SdkCallFn,
    ) -> Result<WorkspaceInventory, OpenCodeRuntimeError> {
        let commands = tokio::time::timeout(self.probe_timeout(), load_open_code_commands(&client));
        let models = tokio::time::timeout(
            Duration::from_secs(10),
            load_open_code_provider_catalog(&client, &client),
        );
        let (skills, commands, models) = tokio::join!(
            self.runtime.load_open_code_skills(&client),
            commands,
            models
        );
        let (commands, slash_commands_pending) = match commands {
            Ok(Ok(commands)) => (commands, Some(false)),
            Err(_) => (Vec::new(), Some(true)),
            // SDK errors leave command discovery to the provider's health.
            Ok(Err(_)) => (Vec::new(), None),
        };
        let models = match models {
            Ok(Ok((provider_list, agents))) => open_code_provider_models(
                &self.settings.custom_models,
                &OpenCodeInventory {
                    provider_list,
                    agents,
                    skills: Vec::new(),
                    commands: None,
                },
            )
            .map(|models| with_flavor_option_ids(&self.flavor, models)),
            _ => None,
        };
        Ok(WorkspaceInventory {
            skills: skills?,
            commands,
            slash_commands_pending,
            models,
        })
    }

    async fn load_workspace_for_cwd(
        &self,
        cwd: &str,
    ) -> Result<WorkspaceInventory, OpenCodeRuntimeError> {
        let client_for = |base_url: String, server_password: Option<String>| {
            self.runtime
                .create_open_code_sdk_client(&CreateOpenCodeSdkClientInput {
                    base_url,
                    directory: cwd.to_owned(),
                    server_password,
                })
        };
        if self.settings.server_url.trim().is_empty() {
            return self
                .server_owner
                .with_server(|server| {
                    let client = client_for(server.url, server.server_password);
                    self.load_workspace_inventory(client)
                })
                .await
                .map_err(tree_error);
        }
        let server = self
            .runtime
            .connect_to_open_code_server(&ConnectToOpenCodeServerInput {
                binary_path: self.settings.binary_path.clone(),
                directory: cwd.to_owned(),
                server_url: Some(self.settings.server_url.clone()),
                server_password: self.password(),
                environment: Some(process_env(&self.environment)),
                port: None,
                hostname: None,
                timeout_ms: None,
            })
            .await?;
        let client = client_for(server.url.clone(), self.password());
        self.load_workspace_inventory(client).await
    }

    /// `snapshotForCwd` over the machine's snapshot.
    async fn snapshot_for_cwd(
        &self,
        mut snapshot: Value,
        cwd: &str,
    ) -> Result<Value, ProviderDriverError> {
        let probed = self.probe.get().await.map_err(|error| {
            self.error(
                format!("Failed to probe OpenCode for '{cwd}'"),
                error.detail,
            )
        })?;
        if !is_v2(Some(&probed)) {
            let detail = format!("Failed to probe OpenCode commands and skills for '{cwd}'");
            let inventory =
                tokio::time::timeout(2 * self.probe_timeout(), self.load_workspace_for_cwd(cwd))
                    .await
                    .map_err(|error| self.error(detail.clone(), error))?
                    .map_err(|error| self.error(detail, error.detail))?;
            set_workspace_models(&mut snapshot, inventory.models);
            snapshot["skills"] = json!(open_code_skills_to_server_provider_skills(
                &inventory.skills
            ));
            snapshot["slashCommands"] = json!(
                open_code_commands_to_server_provider_slash_commands(Some(&inventory.commands))
            );
            set_or_remove(
                &mut snapshot,
                "slashCommandsPending",
                inventory.slash_commands_pending.map(Value::from),
            );
            return Ok(snapshot);
        }
        // A project's opencode.jsonc can define its own providers.
        let models = self.open_code2.with_connection(|connection| async move {
            let read = directory_catalog(&connection.api, Some(cwd.to_owned()));
            let settled =
                read_settled_open_code2_catalog(&read, &self.environment, &self.sleep).await;
            self.catalog_watch.follow(
                &connection.url,
                subscribe(&connection.api),
                read,
                Some(FollowedDirectory {
                    cwd: cwd.to_owned(),
                    settled: settled.clone(),
                }),
            );
            Ok::<_, OpenCodeRuntimeError>(settled)
        });
        // Leaves room for the reads around the scan wait, which uses the same override.
        let workspace = tokio::time::timeout(
            2 * self.probe_timeout(),
            self.list_open_code2_workspace(cwd),
        );
        let (models, workspace) = tokio::join!(models, workspace);
        let detail = format!("Failed to list OpenCode commands and skills for '{cwd}'");
        let workspace = workspace
            .map_err(|error| self.error(detail.clone(), error))?
            .map_err(|error| self.error(detail, error.detail))?;
        let models = models
            .ok()
            .flatten()
            .map(|catalog| open_code2_provider_models(&self.settings.custom_models, &catalog));
        set_workspace_models(&mut snapshot, models);
        snapshot["skills"] = json!(open_code2_skills_to_server_provider_skills(
            &workspace.skills
        ));
        snapshot["slashCommands"] = json!(open_code2_commands_to_server_provider_slash_commands(
            &workspace.commands
        ));
        // A finished scan lists at least the built-ins. None means it timed out, so the registry
        // decides from the provider's health.
        set_or_remove(
            &mut snapshot,
            "slashCommandsPending",
            (!workspace.commands.is_empty()).then_some(Value::Bool(false)),
        );
        Ok(snapshot)
    }
}

struct WorkspaceInventory {
    skills: Vec<Value>,
    commands:
        Vec<crate::provider_opencode::server_open_code_runtime_inventory::OpenCodeSlashCommand>,
    slash_commands_pending: Option<bool>,
    models: Option<Vec<Value>>,
}

async fn read_workspace(
    api: &Arc<OpenCode2Api>,
    directory: &str,
) -> Result<OpenCode2Workspace, OpenCodeRuntimeError> {
    let (skills, commands) = tokio::join!(
        api.client.skill_list(Some(directory)),
        api.client.command_list(Some(directory))
    );
    let skills =
        skills.map_err(|error| OpenCodeRuntimeError::new("skill.list", error.to_string()))?;
    let commands =
        commands.map_err(|error| OpenCodeRuntimeError::new("command.list", error.to_string()))?;
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    Ok(OpenCode2Workspace {
        skills: skills
            .iter()
            .map(|skill| OpenCode2WorkspaceSkill {
                id: text(&skill["id"]),
                name: text(&skill["name"]),
                path: text(&skill["path"]),
                description: skill["description"].as_str().map(str::to_owned),
            })
            .collect(),
        commands: commands
            .iter()
            .map(|command| OpenCode2WorkspaceCommand {
                name: text(&command["name"]),
                description: command["description"].as_str().map(str::to_owned),
            })
            .collect(),
    })
}

/// `withFlavorOptionIds`.
pub(super) fn with_flavor_option_ids(
    flavor: &OpenCodeFlavor,
    mut models: Vec<Value>,
) -> Vec<Value> {
    if flavor.text.driver == "opencode" {
        return models;
    }
    for model in &mut models {
        let descriptors = model
            .pointer_mut("/capabilities/optionDescriptors")
            .and_then(Value::as_array_mut);
        for descriptor in descriptors.into_iter().flatten() {
            let renamed = match descriptor["id"].as_str() {
                Some("variant") => flavor.text.variant_option_id,
                Some("agent") => flavor.text.agent_option_id,
                _ => continue,
            };
            descriptor["id"] = json!(renamed);
        }
    }
    models
}

fn set_or_remove(snapshot: &mut Value, key: &str, value: Option<Value>) {
    let Some(object) = snapshot.as_object_mut() else {
        return;
    };
    match value {
        Some(value) => object.insert(key.to_owned(), value),
        None => object.remove(key),
    };
}

/// `workspaceModelsFor`: an unread catalog keeps what the registry found before rather than the
/// machine catalog.
fn set_workspace_models(snapshot: &mut Value, cwd_models: Option<Vec<Value>>) {
    let Some(cwd_models) = cwd_models else {
        snapshot["workspaceModelsPending"] = json!(true);
        return;
    };
    // Compare as the server writes them.
    let mut with_cwd = snapshot.clone();
    with_cwd["models"] = json!(cwd_models);
    let written = serde_json::from_value::<ServerProvider>(with_cwd)
        .map(|provider| json!(provider.models))
        .unwrap_or_else(|_| json!(cwd_models));
    if written != snapshot["models"] {
        snapshot["models"] = written.clone();
        snapshot["workspaceModels"] = written;
    }
}

/// `makeOpenCodeDriver(flavor).create`.
pub async fn create_open_code_provider_instance(
    flavor: OpenCodeFlavor,
    input: ProviderDriverCreateInput<OpenCodeSettings>,
    env: OpenCodeDriverEnv,
) -> Result<(ProviderInstance, DriverSnapshot<OpenCodeSettings>), ProviderDriverError> {
    let driver = flavor.text.driver;
    let services = env.adapter.clone();
    let runtime = Arc::clone(&services.runtime);
    let cwd = services.host.cwd.clone();
    let environment = Arc::new(merge_provider_instance_environment(
        Some(&provider_instance_variables(&input.environment)),
        &services.host_environment,
        &services.home,
        &services.platform,
    ));
    let identity = DriverIdentity::new(driver, &input);
    // The limits and compatibility notes belong to OpenCode itself, which a fork is not.
    let is_open_code = driver == "opencode";
    let compatibility: Arc<ProviderCompatibilityLookup> = if is_open_code {
        Arc::clone(&services.host.compatibility)
    } else {
        Arc::new(|_, _| None)
    };
    let settings = effective_config(&input, &services.home);
    let password = settings
        .server_password
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let run_command = run_command_of(Arc::clone(&runtime));
    let probe = RuntimeProbe {
        state: Default::default(),
        run_command: Arc::clone(&run_command),
        http_get: Arc::clone(&env.http_get),
        binary_path: settings.binary_path.clone(),
        server_url: settings.server_url.clone(),
        server_password: password.clone(),
        environment: Arc::clone(&environment),
    };

    let resolve_maintenance = {
        let services = Arc::clone(&env.snapshot.maintenance);
        let (probe, run_command) = (probe.clone(), Arc::clone(&run_command));
        let (binary_path, environment) = (settings.binary_path.clone(), Arc::clone(&environment));
        let local_server = is_local_open_code_server_url(&settings.server_url);
        make_cached_provider_maintenance_resolution(move || {
            let services = Arc::clone(&services);
            let (probe, run_command) = (probe.clone(), Arc::clone(&run_command));
            let (binary_path, environment) = (binary_path.clone(), Arc::clone(&environment));
            Box::pin(async move {
                let installed = if local_server {
                    probe_open_code_binary(
                        &run_command,
                        &binary_path,
                        &provider_probe_environment(&environment),
                    )
                    .await
                    .ok()
                } else {
                    None
                };
                let probed = match installed {
                    Some(probed) => Some(probed),
                    None => probe.get().await.ok(),
                };
                match probed {
                    // Kilo CLI is not an OpenCode package; it updates with its own installer.
                    Some(probed) if !is_kilo_command_path(&binary_path) => {
                        resolve_provider_maintenance_capabilities_effect(
                            &services,
                            &open_code_update_for(&probed.generation),
                            Some(&binary_path),
                            Some((*environment).clone()),
                        )
                        .await
                    }
                    _ => no_update(driver),
                }
            })
        })
    };
    let resolve_maintenance = Arc::new(resolve_maintenance);
    let enabled = settings.enabled;
    let maintenance = {
        let (cached, probe) = (Arc::clone(&resolve_maintenance), probe.clone());
        Arc::new(move |fresh: bool| {
            let (cached, probe) = (Arc::clone(&cached), probe.clone());
            async move {
                if !enabled {
                    return Arc::new(no_update(driver));
                }
                if fresh {
                    let _ = probe.refresh().await;
                }
                cached.get(fresh).await
            }
            .boxed()
        })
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
            server_password: password.clone(),
            directory: cwd.clone(),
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
    let orchestration_adapter: Arc<dyn ProviderAdapterV2> = Arc::new(SelectedAdapter {
        instance_id: input.instance_id.clone(),
        probe: probe.clone(),
        v1,
        v2: match &env.open_code2_adapter {
            Some(make) => make(&input.instance_id, Arc::clone(&open_code2)),
            None => Arc::new(
                make_open_code2_adapter_v2(
                    &input.instance_id,
                    OpenCode2AdapterServices {
                        server: Arc::clone(&open_code2),
                        id_allocator: Arc::clone(&env.id_allocator),
                        host: services.host.clone(),
                        mcp_sessions: services.mcp_sessions.clone(),
                        continuation_requests: services.continuation_requests.clone(),
                        gateway: services.gateway_access.clone(),
                        log_warning: Arc::clone(&services.log_warning),
                        stat: file_stat(),
                        timeouts: OpenCode2Timeouts::default(),
                    },
                )
                .with_log_info(Arc::clone(&env.log_info)),
            ),
        },
    });

    let (catalog_watch, rescans) =
        make_open_code2_catalog_watch((*environment).clone(), Arc::clone(&env.sleep));
    let catalog_watch = Arc::new(catalog_watch);
    let scans = Arc::<Mutex<Scans>>::default();
    // A session or text generation can start the server too, and reads no catalog when it does.
    let mut connections = open_code2.connections();
    let follower = {
        let (watch, scans, cwd) = (Arc::clone(&catalog_watch), Arc::clone(&scans), cwd.clone());
        tokio::spawn(async move {
            let mut followers = JoinSet::new();
            loop {
                let connection = match connections.recv().await {
                    Ok(connection) => connection,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                };
                let scanned = Arc::<Mutex<HashSet<String>>>::default();
                *lock(&scans) = Scans {
                    url: connection.url.clone(),
                    scanned: Arc::clone(&scanned),
                };
                let api = Arc::clone(&connection.api);
                followers.spawn(async move {
                    if let Ok(events) = api.events().await {
                        follow_open_code2_scans(location_events(events), |directory| {
                            lock(&scanned).insert(directory);
                            std::future::ready(())
                        })
                        .await;
                    }
                });
                follow_machine_catalog(&watch, &connection, &cwd);
            }
        })
    };
    let follower = AbortOnDrop(follower.abort_handle());

    let model_loader = {
        let (server, watch, cwd) = (
            Arc::clone(&open_code2),
            Arc::clone(&catalog_watch),
            cwd.clone(),
        );
        let list: ListOpenCode2ModelsFn = Arc::new(move || {
            let (server, watch, cwd) = (Arc::clone(&server), Arc::clone(&watch), cwd.clone());
            async move {
                server
                    .with_connection(|connection| async move {
                        follow_machine_catalog(&watch, &connection, &cwd);
                        load_open_code2_catalog(
                            &list_models(&connection.api),
                            &list_providers(&connection.api),
                            machine_directory(&connection, &cwd).as_deref(),
                        )
                        .await
                    })
                    .await
                    .map_err(tree_error)
            }
            .boxed()
        });
        Arc::new(make_open_code2_model_loader(
            list,
            (*environment).clone(),
            Arc::clone(&env.sleep),
        ))
    };

    let text_generation = {
        let connector = Arc::clone(&runtime);
        let creator = Arc::clone(&runtime);
        let v1: Runner = make_open_code_text_generation(OpenCodeTextGenerationServices {
            log_warning: None,
            settings: settings.clone(),
            flavor: flavor.text,
            server_owner: Arc::clone(&server_owner),
            connect: Arc::new(move |input: OpenCodeConnectInput| {
                let runtime = Arc::clone(&connector);
                Box::pin(async move {
                    let server = runtime
                        .connect_to_open_code_server(&ConnectToOpenCodeServerInput {
                            binary_path: input.binary_path,
                            directory: input.directory,
                            server_url: Some(input.server_url),
                            server_password: input.server_password,
                            environment: None,
                            port: None,
                            hostname: None,
                            timeout_ms: None,
                        })
                        .await?;
                    Ok(OpenCodeServerProcess {
                        url: server.url.clone(),
                        server_password: server.server_password.clone(),
                        version: server.version.clone(),
                    })
                })
            }),
            create_client: Arc::new(move |base_url, directory, server_password| {
                creator.create_open_code_sdk_client(&CreateOpenCodeSdkClientInput {
                    base_url,
                    directory,
                    server_password,
                })
            }),
            compatibility: Arc::clone(&compatibility),
            resolve_attachment_path: Arc::clone(&services.host.resolve_attachment_path),
        });
        let v2: Runner = make_open_code2_text_generation(OpenCode2TextGenerationServices {
            server: Arc::clone(&open_code2),
            client: Arc::new(open_code2_calls),
            resolve_attachment_path: Arc::clone(&services.host.resolve_attachment_path),
            log_warning: {
                let log_error = Arc::clone(&env.snapshot.log_error);
                Arc::new(move |line| log_error(line))
            },
        });
        let probe = probe.clone();
        from_runner(
            Arc::new(move |request: Request| {
                let (probe, v1, v2) = (probe.clone(), Arc::clone(&v1), Arc::clone(&v2));
                Box::pin(async move {
                    if is_v2(probe.resolve().await.ok().as_ref()) {
                        v2(request).await
                    } else {
                        v1(request).await
                    }
                })
            }),
            Arc::new(GitBranchNames),
        )
    };

    let usage_limits: Arc<dyn Fn() -> BoxFuture<'static, Option<_>> + Send + Sync> = {
        let unsupported_version = Arc::<Mutex<Option<String>>>::default();
        let (probe, server, environment) = (
            probe.clone(),
            Arc::clone(&open_code2),
            Arc::clone(&environment),
        );
        let (server_url, url, cwd) = (
            settings.server_url.clone(),
            env.go_usage_url.clone(),
            cwd.clone(),
        );
        let now_iso = Arc::clone(&env.snapshot.now_iso);
        Arc::new(move || {
            let (probe, server, environment) =
                (probe.clone(), Arc::clone(&server), Arc::clone(&environment));
            let (server_url, url, cwd) = (server_url.clone(), url.clone(), cwd.clone());
            let (now_iso, unsupported) = (Arc::clone(&now_iso), Arc::clone(&unsupported_version));
            async move {
                if !is_open_code {
                    return None;
                }
                let legacy = || {
                    read_open_code_go_usage_limits_with(
                        enabled,
                        &server_url,
                        &environment,
                        &url,
                        Duration::from_secs(5),
                    )
                };
                let read = async {
                    if !enabled {
                        return Ok(legacy().await);
                    }
                    let runtime = probe.get().await.map_err(|error| error.detail)?;
                    if runtime.generation == "v1"
                        || lock(&unsupported).as_ref() == Some(&runtime.version)
                    {
                        return Ok(legacy().await);
                    }
                    let limits = server
                        .with_connection(|connection| async move {
                            Ok::<_, OpenCodeRuntimeError>(connection.api.usage_limits(&cwd).await)
                        })
                        .await
                        .map_err(|error| tree_error(error).detail)?;
                    if limits.is_none() {
                        *lock(&unsupported) = Some(runtime.version.clone());
                    }
                    if let Some(limits) = &limits
                        && !is_unsupported(limits)
                    {
                        return Ok(limits.clone());
                    }
                    // Without a Console workspace the server reports nothing, but a local Go key
                    // still has usage.
                    let legacy = legacy().await;
                    Ok::<_, String>(match limits {
                        Some(limits) if is_unsupported(&legacy) => limits,
                        _ => legacy,
                    })
                };
                let limits = match tokio::time::timeout(Duration::from_secs(10), read).await {
                    Ok(Ok(limits)) => json!(limits),
                    _ => json!({
                        "checkedAt": now_iso(),
                        "windows": [],
                        "unavailable": {
                            "reason": "probeFailed",
                            "message": "OpenCode could not read workspace usage.",
                        },
                    }),
                };
                serde_json::from_value(limits).ok()
            }
            .boxed()
        })
    };

    let status_services = Arc::new(OpenCodeStatusServices::new(
        Arc::clone(&runtime),
        Arc::clone(&server_owner),
        compatibility,
    ));
    let check: Arc<dyn Fn() -> BoxFuture<'static, Map<String, Value>> + Send + Sync> = {
        let (flavor, settings) = (flavor.clone(), settings.clone());
        let (probe, run_command, environment) = (
            probe.clone(),
            Arc::clone(&run_command),
            Arc::clone(&environment),
        );
        let (gateway, usage_limits, cwd) =
            (Arc::clone(&gateway), Arc::clone(&usage_limits), cwd.clone());
        let (now_iso, instance_id) = (Arc::clone(&env.snapshot.now_iso), input.instance_id.clone());
        let log_error = Arc::clone(&env.snapshot.log_error);
        Arc::new(move || {
            let (flavor, settings) = (flavor.clone(), settings.clone());
            let (probe, run_command) = (probe.clone(), Arc::clone(&run_command));
            let (environment, cwd) = (Arc::clone(&environment), cwd.clone());
            let (gateway, usage_limits) = (gateway.resolution(), usage_limits());
            let (status_services, model_loader) =
                (Arc::clone(&status_services), Arc::clone(&model_loader));
            let (now_iso, instance_id) = (Arc::clone(&now_iso), instance_id.clone());
            let log_error = Arc::clone(&log_error);
            async move {
                // A configured loopback server reports its running version. Probe the local CLI
                // separately so a completed npm update is not mistaken for a failure while that
                // independently managed server still runs the previous binary.
                let installed_version = async {
                    if !(settings.enabled && is_local_open_code_server_url(&settings.server_url)) {
                        return None;
                    }
                    probe_open_code_binary(
                        &run_command,
                        &settings.binary_path,
                        &provider_probe_environment(&environment),
                    )
                    .await
                    .ok()
                    .map(|probed| probed.version)
                };
                let checked_at = now_iso();
                let environment_map = process_env(&environment);
                let mut services = OpenCodeStatusServices {
                    connect_to_open_code_server: Arc::clone(
                        &status_services.connect_to_open_code_server,
                    ),
                    load_open_code_inventory: Arc::clone(&status_services.load_open_code_inventory),
                    server_owner: Arc::clone(&status_services.server_owner),
                    compatibility: Arc::clone(&status_services.compatibility),
                    log_warning: Arc::clone(&status_services.log_warning),
                };
                services.log_warning = Arc::new(move |warning| {
                    log_error(&format!("{warning} providerInstanceId={instance_id}"));
                });
                let provider = check_open_code_provider_status(
                    CheckOpenCodeProviderStatusInput {
                        settings: &settings,
                        cwd: &cwd,
                        environment: Some(&environment_map),
                        checked_at: &checked_at,
                    },
                    &services,
                    async {
                        probe.refresh().await.map_err(|error| ProbeRuntimeError {
                            operation: error.operation.clone(),
                            detail: error.detail.clone(),
                            cause: error.cause.clone(),
                        })
                    },
                    model_loader.load(),
                );
                let (installed_version, mut provider, usage_limits, gateway) =
                    tokio::join!(installed_version, provider, usage_limits, gateway);
                if let Some(usage_limits) = usage_limits {
                    provider.insert("usageLimits".to_owned(), json!(usage_limits));
                }
                if let Some(version) = installed_version {
                    provider.insert("installedVersion".to_owned(), json!(version));
                }
                let note = open_code_gateway_status_note(
                    gateway.as_ref(),
                    !settings.server_url.trim().is_empty(),
                );
                if let Some(note) = note
                    && provider.get("enabled") == Some(&Value::Bool(true))
                {
                    let message = match provider.get("message").and_then(Value::as_str) {
                        Some(message) if !message.is_empty() => format!("{message} {note}"),
                        _ => note,
                    };
                    provider.insert("message".to_owned(), json!(message));
                }
                stamp(&flavor, provider)
            }
            .boxed()
        })
    };

    let instance = Arc::new(Instance {
        flavor: flavor.clone(),
        settings: settings.clone(),
        environment: Arc::clone(&environment),
        cwd,
        instance_id: input.instance_id.clone(),
        runtime: Arc::clone(&runtime),
        probe,
        server_owner,
        open_code2: Arc::clone(&open_code2),
        catalog_watch: Arc::clone(&catalog_watch),
        scans,
        sleep: Arc::clone(&env.sleep),
    });

    let server_url = settings.server_url.trim().to_owned();
    let after_update = (!server_url.is_empty()).then(|| {
        let service = Arc::clone(&env.service);
        let instance = Arc::clone(&instance);
        let binary_path = settings.binary_path.clone();
        let replace = move || {
            let (service, instance) = (Arc::clone(&service), Arc::clone(&instance));
            let run_command = Arc::clone(&run_command);
            let (binary_path, server_url) = (binary_path.clone(), server_url.clone());
            async move {
                let replaced = replace_outdated_service(
                    &run_command,
                    &service,
                    instance.runtime.agent_scope.as_ref(),
                    ReplaceOutdatedServiceInput {
                        binary_path,
                        server_url,
                        environment: process_env(&instance.environment),
                    },
                )
                .await;
                instance.open_code2.forget();
                replaced.map_err(|error| {
                    instance.error(
                        "Failed to replace the OpenCode service after an update.".to_owned(),
                        error.detail,
                    )
                })
            }
            .boxed()
        };
        Box::new(replace) as Box<dyn Fn() -> _ + Send + Sync>
    });

    let enrich = {
        let (maintenance, watch) = (Arc::clone(&maintenance), Arc::clone(&catalog_watch));
        let services = env.snapshot.clone();
        let custom_models = settings.custom_models.clone();
        Arc::new(
            move |input: EnrichSnapshotInput<ProviderSnapshotSettings<OpenCodeSettings>>| {
                let maintenance = maintenance(false);
                let mut changes = watch.changes();
                let services = services.clone();
                let custom_models = custom_models.clone();
                async move {
                    // Each publication replaces the whole snapshot, so both sources publish their
                    // combination.
                    let published = tokio::sync::Mutex::new((input.snapshot.clone(), None));
                    let publish = |state: &(ServerProvider, Option<Vec<OpenCode2Model>>)| {
                        let (enriched, catalog) = state;
                        let combined = catalog.as_ref().and_then(|catalog| {
                            let Value::Object(map) = json!(enriched) else {
                                return None;
                            };
                            let map = with_open_code2_catalog(map, &custom_models, catalog);
                            serde_json::from_value(Value::Object(map)).ok()
                        });
                        (input.publish_snapshot)(combined.unwrap_or_else(|| enriched.clone()));
                    };
                    let advisory = async {
                        let maintenance = maintenance.await;
                        let now_iso = Arc::clone(&services.now_iso);
                        let enriched = enrich_provider_snapshot_with_version_advisory(
                            &services.latest_versions,
                            &services.http_client,
                            move || now_iso(),
                            input.snapshot.clone(),
                            Some(&maintenance),
                            Some(input.settings.enable_provider_update_checks),
                        )
                        .await;
                        let mut state = published.lock().await;
                        state.0 = enriched;
                        publish(&state);
                    };
                    let catalogs = async {
                        loop {
                            let listed = changes.borrow_and_update().clone();
                            if let Some(listed) = listed {
                                let mut state = published.lock().await;
                                state.1 = Some(listed.to_vec());
                                publish(&state);
                            }
                            if changes.changed().await.is_err() {
                                break;
                            }
                        }
                    };
                    tokio::join!(advisory, catalogs);
                }
                .boxed()
            },
        )
    };

    let initial = {
        let pending = make_pending_open_code_provider(&settings, &(env.snapshot.now_iso)());
        stamp(&flavor, pending)
    };
    let snapshot = make_driver_snapshot_with(
        DriverSnapshotInput {
            settings: settings.clone(),
            identity: identity.clone(),
            // Both of its readers are replaced below.
            resolve_maintenance: manual_only_maintenance(driver),
            initial,
            check,
            enrich_version_advisory: false,
        },
        DriverSnapshotHooks {
            resolve_maintenance: Some({
                let maintenance = Arc::clone(&maintenance);
                Arc::new(move |fresh| {
                    let maintenance = maintenance(fresh);
                    async move { capabilities(&maintenance.await) }.boxed()
                })
            }),
            enrich: Some(enrich),
            // A failed or still-loading catalog must recover without a manual refresh. Healthy
            // instances need no recurring server starts.
            refresh_on_interval: RefreshOnInterval::When(Arc::new(|snapshot| {
                let snapshot = json!(snapshot);
                snapshot["enabled"] == true
                    && snapshot["installed"] == true
                    && snapshot["status"] != "ready"
                    && snapshot["auth"]["status"] == "unknown"
            })),
            check_usage_limits: Some(usage_limits),
            check_provider_on_settings_change: Some(Arc::new(|_, _| false)),
            ..DriverSnapshotHooks::default()
        },
        &env.snapshot,
    )
    .await
    .map_err(|cause| {
        instance.error(format!("Failed to build OpenCode snapshot: {cause}"), cause)
    })?;

    let machine = Arc::clone(&snapshot);
    let invalidated = Arc::clone(&open_code2);
    // The follower lives as long as the instance can read a workspace.
    let follower = Arc::new(follower);
    let provider_instance = ProviderInstance {
        instance_id: input.instance_id,
        driver_kind: driver.to_owned(),
        continuation_identity: identity.continuation,
        display_name: input.display_name,
        accent_color: input.accent_color,
        enabled: input.enabled,
        snapshot: snapshot_json(&snapshot).await,
        // A scan never installs OpenCode: without an offline probe result it fails and keeps the
        // last inventory rather than guessing 1.x.
        snapshot_for_cwd: Some(Box::new(move |cwd: &str| {
            let (instance, machine) = (Arc::clone(&instance), Arc::clone(&machine));
            let follower = Arc::clone(&follower);
            let cwd = cwd.to_owned();
            async move {
                let _follower = follower;
                let machine = json!(machine.get_snapshot().await);
                if !instance.settings.enabled {
                    return Ok(machine);
                }
                instance.snapshot_for_cwd(machine, &cwd).await
            }
            .boxed()
        })),
        workspace_rescans: Some(
            futures::stream::unfold(rescans, |mut rescans| async move {
                rescans.recv().await.map(|cwd| (cwd, rescans))
            })
            .boxed(),
        ),
        refresh_models: None,
        invalidate_caches: Some(Arc::new(move || {
            invalidated.forget();
            async {}.boxed()
        })),
        after_update,
        consume_reset_credit: None,
        orchestration_adapter: Box::new(orchestration_adapter),
        text_generation: Box::new(text_generation),
        auth: None,
        acp_session_management: None,
    };
    Ok((provider_instance, snapshot))
}

fn follow_machine_catalog(
    watch: &OpenCode2CatalogWatch,
    connection: &OpenCode2Connection,
    cwd: &str,
) {
    watch.follow(
        &connection.url,
        subscribe(&connection.api),
        directory_catalog(&connection.api, machine_directory(connection, cwd)),
        None,
    );
}

fn no_update(driver: &str) -> ResolvedMaintenance {
    ResolvedMaintenance::from_basic(make_manual_only_provider_maintenance_capabilities(
        ManualOnlyInput {
            provider: driver.to_owned(),
            package_name: None,
            install_path: None,
            has_lookup: false,
            manual_command: None,
        },
    ))
}

fn is_unsupported(limits: &ServerProviderUsageLimits) -> bool {
    json!(limits)["unavailable"]["reason"] == "unsupported"
}

/// `withFlavorOptionIds` and `flavor.present`, the flavor's part of `stampIdentity`.
fn stamp(flavor: &OpenCodeFlavor, mut draft: Map<String, Value>) -> Map<String, Value> {
    if let Some(Value::Array(models)) = draft.remove("models") {
        let models = with_flavor_option_ids(flavor, models);
        draft.insert("models".to_owned(), Value::Array(models));
    }
    if let Some(present) = &flavor.present {
        present(&mut draft);
    }
    draft
}
