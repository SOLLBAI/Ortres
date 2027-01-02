//! `AcpRegistryCatalog` of AcpRegistrySupport.ts for a server without Node: what an instance of an
//! ACP agent starts, and what the search, prepare and uninstall of [`crate::acp_registry_catalog`]
//! otherwise ask Node for. Both use the folders that Node uses.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _};
use ortres_provider::provider_acp_registry::server_acp_registry_support::package_command_candidates::with_preferred_path;
use ortres_provider::provider_acp_registry::server_acp_registry_support::paths::{
    AcpRegistryInspection, ResolvedAcpRegistryDistribution, resolve_acp_registry_distribution,
};
use ortres_provider::provider_acp_registry::server_acp_registry_support::with_cline_thinking::{
    AcpSpawnInput, ResolvedAcpRegistryAgent, UNPACKING_AGENT_IDS, find_agent,
    validate_local_executable, with_cline_thinking,
};
use ortres_provider::provider_acp_registry::server_acp_registry_support::{
    ACP_REGISTRY_URL, AcpRegistryAgent, AcpRegistryError, MAX_REGISTRY_BYTES, package_manager_for,
    resolve_acp_registry_platform_target,
};
use ortres_provider::provider_acp_registry::server_auth::{
    AcpAuthRuntimeFactory, AcpRegistryAuthCatalog, Runtime,
};
use ortres_provider::server_extension_binary::updated_extension_binary_candidates;
use ortres_provider::server_m3_native_acp::{
    M3_AGENT_HOST_PATH_ENV, M3_NATIVE_AGENT_ID, M3AgentHostCandidateInput,
    m3_agent_host_candidates, m3_agent_host_executable_name,
};
use ortres_provider::provider_acp_registry::server_probe::acp_registry_probe_result::{
    AcpError, AcpRegistryCatalog, AcpSessionRuntime, AcpSessionRuntimeFactory,
    AcpSessionRuntimeOptions,
};
use ortres_provider::provider_acp_registry::server_runtime_factories::AcpRegistryRuntimes;
use ortres_provider::provider_acp::server_adapter::acp_session_runtime_options::AcpSessionRuntimeLayer;
use ortres_provider::server_acp_session_router::AcpError as ThreadAcpError;
use ortres_provider::server_acp_session_runtime::make_acp_session_runtime;
use ortres_provider::server_acp_session_runtime::spawn::{AcpProcessHost, AcpProcessWatch};
use ortres_provider::settings::{AcpRegistryDistributionPreference, AcpRegistrySettings};
use ortres_shared::host_process;
use ortres_shared::js_text::js_trim;
use ortres_shared::pty_adapter::{
    PtyAdapter, PtyExitEvent, PtyProcess, PtySpawnError, PtySpawnInput,
};
use ortres_shared::shell::resolve_spawn_executable_with_node;
use serde_json::{Value, json};
use tokio::runtime::Handle;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::time::Instant;

use crate::acp_registry_catalog::install::{Installed, Installer, Stop, error, install_failed};
use crate::acp_registry_catalog::prepare::StopOnDrop;
use crate::acp_registry_catalog::{
    OpenArchive, REQUEST_TIMEOUT, archives, client, decode_index_value, write_cache,
};
use crate::usage_instances::node_environment;

type Environment = HashMap<String, String>;
type Outcome<T> = Result<T, AcpRegistryError>;
type Agents = Arc<Vec<AcpRegistryAgent>>;

/// `PREPARED_BINARY_RESERVATION_MS`.
const PREPARED_BINARY_RESERVATION: Duration = Duration::from_secs(30);
/// Windows keeps the files of a killed process locked for a few seconds after it ends.
const REMOVE_RETRY_DELAY: Duration = Duration::from_secs(2);
const REMOVE_RETRY_COUNT: usize = 30;

pub struct Catalog {
    platform: String,
    architecture: String,
    platform_target: Option<&'static str>,
    cache_file: PathBuf,
    tools_dir: String,
    runtime_temp_dir: PathBuf,
    registry_url: String,
    client: Option<reqwest::Client>,
    open_archive: OpenArchive,
    index: Mutex<Option<Agents>>,
    /// Held during a download, so those that wait for it share its result.
    refreshing: tokio::sync::Mutex<()>,
    /// Counts the changes of `index` by `refresh`.
    revision: AtomicU64,
    /// One place per agent: a long install only blocks work on the same agent.
    install_permits: Mutex<HashMap<String, Arc<Semaphore>>>,
    /// Until when an installed binary is kept for the instance that is about to use it.
    reservations: Mutex<HashMap<String, Instant>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The environment that Node's server has.
fn host_environment() -> Environment {
    node_environment().unwrap_or_default().into_iter().collect()
}

fn unavailable(detail: impl Into<String>) -> AcpRegistryError {
    error("registry_unavailable", detail)
}

fn preference_name(preference: AcpRegistryDistributionPreference) -> &'static str {
    match preference {
        AcpRegistryDistributionPreference::Auto => "auto",
        AcpRegistryDistributionPreference::Binary => "binary",
        AcpRegistryDistributionPreference::Npx => "npx",
        AcpRegistryDistributionPreference::Uvx => "uvx",
    }
}

impl Catalog {
    pub fn new(base_dir: &Path) -> anyhow::Result<Self> {
        let client = client();
        let open_archive = archives(client.clone());
        Self::with_downloads(base_dir, ACP_REGISTRY_URL, client, open_archive)
    }

    fn with_downloads(
        base_dir: &Path,
        registry_url: &str,
        client: Option<reqwest::Client>,
        open_archive: OpenArchive,
    ) -> anyhow::Result<Self> {
        let (platform, architecture) = (host_process::platform(), host_process::architecture());
        Ok(Self {
            platform: platform.to_owned(),
            architecture: architecture.to_owned(),
            platform_target: resolve_acp_registry_platform_target(platform, architecture),
            cache_file: base_dir.join("caches/acp-registry/registry.json"),
            tools_dir: super::text(&base_dir.join("tools"))?.to_owned(),
            // Short, for the 260 characters of a path on Windows.
            runtime_temp_dir: base_dir.join("userdata/antigravity-tmp/acp-registry"),
            registry_url: registry_url.to_owned(),
            client,
            open_archive,
            index: Mutex::default(),
            refreshing: tokio::sync::Mutex::default(),
            revision: AtomicU64::new(0),
            install_permits: Mutex::default(),
            reservations: Mutex::default(),
        })
    }

    fn is_windows(&self) -> bool {
        self.platform == "win32"
    }

    async fn resolve_executable(&self, command: &str, environment: &Environment) -> Option<String> {
        let home = environment
            .get("HOME")
            .or_else(|| environment.get("USERPROFILE"))
            .filter(|home| !home.is_empty())
            .cloned()
            .unwrap_or_else(host_process::home_directory);
        let command = ortres_paths::expand_home_path(command, &home);
        let (command, platform) = (command, self.platform.clone());
        let environment = environment.clone();
        tokio::task::spawn_blocking(move || {
            resolve_spawn_executable_with_node(&command, &platform, &environment)
        })
        .await
        .ok()
        .flatten()
    }

    async fn fetch_index(&self) -> Outcome<Vec<AcpRegistryAgent>> {
        let not_fetched = || {
            unavailable(format!(
                "Could not fetch ACP Registry index from {}.",
                self.registry_url
            ))
        };
        let client = self.client.as_ref().ok_or_else(not_fetched)?;
        let response = tokio::time::timeout(REQUEST_TIMEOUT, client.get(&self.registry_url).send())
            .await
            .map_err(|_| unavailable("Timed out fetching ACP Registry index."))?
            .map_err(|_| not_fetched())?;
        if !response.status().is_success() {
            return Err(not_fetched());
        }
        let body = tokio::time::timeout(REQUEST_TIMEOUT, async {
            let mut chunks = response.bytes_stream();
            let mut body = Vec::new();
            while let Some(chunk) = chunks.next().await {
                let chunk =
                    chunk.map_err(|_| unavailable("Could not read ACP Registry response body."))?;
                body.extend_from_slice(&chunk);
                if body.len() > MAX_REGISTRY_BYTES {
                    return Err(unavailable(format!(
                        "ACP Registry index exceeds {MAX_REGISTRY_BYTES} bytes."
                    )));
                }
            }
            Ok(body)
        })
        .await
        .map_err(|_| unavailable("Timed out reading ACP Registry response body."))??;
        let text = String::from_utf8(body)
            .map_err(|_| unavailable("ACP Registry index is not valid UTF-8."))?;
        let index = serde_json::from_str(&text)
            .map_err(|_| unavailable("ACP Registry returned invalid JSON."))?;
        let agents = decode_index_value(&index)
            .ok_or_else(|| unavailable("ACP Registry returned an invalid index."))?;
        let cache_file = self.cache_file.clone();
        // An index that cannot be cached still answers.
        let _ = tokio::task::spawn_blocking(move || write_cache(&cache_file, &text)).await;
        Ok(agents)
    }

    async fn cached_index(&self) -> Option<Agents> {
        let cache_file = self.cache_file.clone();
        let agents = tokio::task::spawn_blocking(move || {
            let index = serde_json::from_slice(&fs::read(cache_file).ok()?).ok()?;
            decode_index_value(&index)
        });
        agents.await.ok().flatten().map(Arc::new)
    }

    /// `refreshRegistry`.
    async fn refresh_index(&self) -> Outcome<Agents> {
        let observed = self.revision.load(Ordering::SeqCst);
        let _turn = self.refreshing.lock().await;
        let current = lock(&self.index).clone();
        if let Some(current) = current
            && self.revision.load(Ordering::SeqCst) != observed
        {
            return Ok(current);
        }
        let agents = match self.fetch_index().await {
            Ok(agents) => Arc::new(agents),
            Err(error) => self.cached_index().await.ok_or(error)?,
        };
        *lock(&self.index) = Some(Arc::clone(&agents));
        self.revision.fetch_add(1, Ordering::SeqCst);
        Ok(agents)
    }

    /// `loadRegistry`.
    async fn load_index(&self) -> Outcome<Agents> {
        let current = lock(&self.index).clone();
        if let Some(current) = current {
            return Ok(current);
        }
        match self.cached_index().await {
            Some(cached) => {
                *lock(&self.index) = Some(Arc::clone(&cached));
                Ok(cached)
            }
            None => self.refresh_index().await,
        }
    }

    /// `searchHost`. `reload_index`: a search just wrote the cache file.
    pub async fn search_host(&self, reload_index: bool) -> Value {
        if reload_index {
            let _turn = self.refreshing.lock().await;
            if let Some(cached) = self.cached_index().await {
                *lock(&self.index) = Some(cached);
            }
        }
        let environment = host_environment();
        let mut managers = Vec::new();
        for manager in ["npm", "uv"] {
            if self
                .resolve_executable(manager, &environment)
                .await
                .is_some()
            {
                managers.push(manager);
            }
        }
        json!({
            "platform": self.platform,
            "architecture": self.architecture,
            "packageManagers": managers,
        })
    }

    /// While it is held, nothing else prepares, starts or uninstalls the agent.
    pub async fn install_permit(&self, agent_id: &str) -> Option<OwnedSemaphorePermit> {
        let permit = {
            let mut permits = lock(&self.install_permits);
            let permit = permits.entry(agent_id.to_owned());
            Arc::clone(permit.or_insert_with(|| Arc::new(Semaphore::new(1))))
        };
        // Never closed.
        permit.acquire_owned().await.ok()
    }

    /// `reservePreparedBinary`: call it under the install permit.
    pub fn reserve_prepared_binary(&self, agent_id: &str) {
        let now = Instant::now();
        let mut reservations = lock(&self.reservations);
        reservations.retain(|_, expires_at| *expires_at > now);
        reservations.insert(agent_id.to_owned(), now + PREPARED_BINARY_RESERVATION);
    }

    fn consume_reservation(&self, agent_id: &str) {
        lock(&self.reservations).remove(agent_id);
    }

    /// The check of `whileUninstallable`, under the install permit: no instance uses the agent and
    /// no client just prepared it.
    pub fn may_uninstall(&self, agent_id: &str, settings: &Value) -> bool {
        if is_referenced(agent_id, settings) {
            self.consume_reservation(agent_id);
            return false;
        }
        let expires_at = lock(&self.reservations).get(agent_id).copied();
        expires_at.is_none_or(|expires_at| expires_at <= Instant::now())
    }

    fn installer(&self, environment: &Environment, stop: Stop) -> Installer {
        Installer {
            platform: self.platform.clone(),
            platform_target: self.platform_target,
            environment: environment.clone(),
            tools_dir: self.tools_dir.clone(),
            receipts_dir: self.cache_file.with_file_name("package-installs"),
            open_archive: Arc::clone(&self.open_archive),
            stop,
        }
    }

    /// An install whose caller goes away ends and cleans up before the permit goes back.
    async fn install(
        &self,
        agent: &AcpRegistryAgent,
        distribution: &ResolvedAcpRegistryDistribution,
        environment: &Environment,
    ) -> Outcome<Installed> {
        let permit = self.install_permit(&agent.id).await;
        let stopping = Arc::new(watch::Sender::new(false));
        let _stop_with_caller = StopOnDrop(Arc::clone(&stopping));
        let installer = self.installer(environment, Stop::new(stopping.subscribe(), None));
        let (installed_agent, distribution) = (agent.clone(), distribution.clone());
        let installing = tokio::spawn(async move {
            let installed = installer.install(&installed_agent, &distribution).await;
            (installed, permit)
        });
        let (installed, _permit) = installing.await.map_err(|_| {
            install_failed(format!(
                "Could not install ACP Registry agent {}.",
                agent.id
            ))
        })?;
        if installed.is_ok() {
            self.consume_reservation(&agent.id);
        }
        installed
    }

    /// `followUpdatedExtension`: a command saved from an editor extension keeps working after the
    /// editor updated it.
    async fn follow_updated_extension(command: &str) -> String {
        let command = js_trim(command).to_owned();
        if !Path::new(&command).has_root() {
            return command;
        }
        let given = command.clone();
        let followed = tokio::task::spawn_blocking(move || {
            if fs::exists(&given).unwrap_or(true) {
                return None;
            }
            let candidates = updated_extension_binary_candidates(&given, |folder| {
                let entries = fs::read_dir(folder).into_iter().flatten().flatten();
                entries
                    .filter_map(|entry| entry.file_name().into_string().ok())
                    .collect()
            });
            candidates
                .into_iter()
                .find(|candidate| fs::exists(candidate).unwrap_or(false))
        });
        followed.await.ok().flatten().unwrap_or(command)
    }

    async fn resolve_m3_agent_host(
        &self,
        settings: &AcpRegistrySettings,
        environment: &Environment,
    ) -> Option<String> {
        let executable = host_process::executable_path();
        let folder = Path::new(&executable).parent()?.to_str()?;
        let variables: Vec<(String, String)> = environment.clone().into_iter().collect();
        let candidates = m3_agent_host_candidates(&M3AgentHostCandidateInput {
            command_path: &settings.command_path,
            resources_path: None,
            module_directory: folder,
            platform: &self.platform,
            architecture: &self.architecture,
            environment: &variables,
        });
        for candidate in candidates {
            let executable = self.resolve_executable(&candidate, environment).await;
            if executable.is_some() {
                return executable;
            }
        }
        None
    }

    async fn inspect_local(
        &self,
        settings: &AcpRegistrySettings,
        environment: &Environment,
    ) -> Outcome<AcpRegistryInspection> {
        let (executable, agent_id) = if settings.source == "m3-native" {
            let executable = self.resolve_m3_agent_host(settings, environment).await;
            (executable, M3_NATIVE_AGENT_ID)
        } else {
            let command = Self::follow_updated_extension(&settings.command_path).await;
            if command.is_empty() {
                return Ok(AcpRegistryInspection::Unconfigured);
            }
            let executable = self.resolve_executable(&command, environment).await;
            if let Some(executable) = &executable {
                validate_local_executable(executable, &self.platform)?;
            }
            (executable, js_trim(&settings.command_path))
        };
        Ok(if executable.is_some() {
            AcpRegistryInspection::Ready {
                agent_id: agent_id.to_owned(),
                version: None,
                distribution: "local".to_owned(),
                documentation_url: None,
            }
        } else {
            AcpRegistryInspection::MissingRunner {
                agent_id: None,
                version: None,
                distribution: "local".to_owned(),
                runner: None,
            }
        })
    }

    async fn inspect_agent(
        &self,
        settings: &AcpRegistrySettings,
        environment: &Environment,
    ) -> Outcome<AcpRegistryInspection> {
        if settings.source != "registry" {
            return self.inspect_local(settings, environment).await;
        }
        let agent_id = js_trim(&settings.agent_id).to_owned();
        if agent_id.is_empty() {
            return Ok(AcpRegistryInspection::Unconfigured);
        }
        let index = self.load_index().await?;
        let Some(agent) = index.iter().find(|agent| agent.id == agent_id) else {
            return Ok(AcpRegistryInspection::NotFound { agent_id });
        };
        let preference = preference_name(settings.distribution);
        let distribution =
            resolve_acp_registry_distribution(agent, preference, self.platform_target);
        let version = agent.version.clone();
        let Some(distribution) = distribution else {
            return Ok(AcpRegistryInspection::Unsupported { agent_id, version });
        };
        let documentation_url = agent.website.clone().or_else(|| agent.repository.clone());
        let (ready_id, kind) = (agent_id.clone(), distribution.kind);
        let ready = move |version: Option<String>| AcpRegistryInspection::Ready {
            agent_id: ready_id,
            version,
            distribution: kind.to_owned(),
            documentation_url: documentation_url.filter(|url| !url.is_empty()),
        };
        let command_override = js_trim(&settings.command_path);
        let runner = if command_override.is_empty() {
            package_manager_for(kind)
        } else {
            Some(command_override)
        };
        if let Some(runner) = runner {
            let is_there = self.resolve_executable(runner, environment).await.is_some();
            return Ok(if is_there {
                // Nobody asked an executable of the user for its version.
                ready(command_override.is_empty().then_some(version))
            } else {
                AcpRegistryInspection::MissingRunner {
                    agent_id: Some(agent_id),
                    version: Some(json!(version)),
                    distribution: kind.to_owned(),
                    runner: Some(runner.to_owned()),
                }
            });
        }
        let _permit = self.install_permit(&agent.id).await;
        // Nothing is installed, so nothing has to be stopped.
        let installer = self.installer(environment, Stop::new(watch::channel(false).1, None));
        let target = distribution.binary_target.as_ref();
        let Some(installed) = target.and_then(|target| installer.has_binary(agent, target)) else {
            return Ok(AcpRegistryInspection::Unsupported { agent_id, version });
        };
        self.consume_reservation(&agent.id);
        // An earlier version keeps the agent ready; `resolve` installs the current one.
        Ok(if installed? {
            ready(Some(version))
        } else {
            AcpRegistryInspection::Unprepared {
                agent_id,
                version,
                distribution: "binary".to_owned(),
            }
        })
    }

    async fn resolve_local(
        &self,
        settings: &AcpRegistrySettings,
        cwd: &str,
        environment: &Environment,
    ) -> Outcome<ResolvedAcpRegistryAgent> {
        let (command, args) = if settings.source == "m3-native" {
            let command = self.resolve_m3_agent_host(settings, environment).await;
            let command = command.ok_or_else(|| {
                error(
                    "runner_unavailable",
                    format!(
                        "The bundled M3 native agent host ({}) was not found. Build native/agent-host with Cargo or set {M3_AGENT_HOST_PATH_ENV}.",
                        m3_agent_host_executable_name(&self.platform)
                    ),
                )
            })?;
            (command, settings.command_args.clone())
        } else {
            let executable = Self::follow_updated_extension(&settings.command_path).await;
            if executable.is_empty() {
                return Err(error(
                    "agent_not_configured",
                    "Local ACP provider requires an executable.",
                ));
            }
            let command = self.resolve_executable(&executable, environment).await;
            let command = command.ok_or_else(|| {
                error(
                    "runner_unavailable",
                    "Local ACP executable is not available on this environment's PATH.",
                )
            })?;
            validate_local_executable(&command, &self.platform)?;
            let command = absolute_command(command);
            let args = with_cline_thinking(
                &settings.command_args,
                &settings.agent_id,
                &command,
                &settings.thinking,
            );
            (command, args)
        };
        Ok(ResolvedAcpRegistryAgent {
            agent: None,
            distribution: "local".to_owned(),
            spawn: AcpSpawnInput {
                command,
                args,
                cwd: cwd.to_owned(),
                env: Some(environment.clone()),
                extend_env: None,
                shell: Some(false),
            },
        })
    }

    /// `resolveWithRegistry`.
    async fn resolve_in(
        &self,
        index: &[AcpRegistryAgent],
        settings: &AcpRegistrySettings,
        cwd: &str,
        environment: &Environment,
    ) -> Outcome<ResolvedAcpRegistryAgent> {
        if js_trim(&settings.agent_id).is_empty() {
            return Err(error(
                "agent_not_configured",
                "ACP Registry provider requires a registry agent ID.",
            ));
        }
        let agent = find_agent(index, &settings.agent_id)?;
        let distribution = self.compatible_distribution(&agent, settings.distribution)?;
        let command_override = js_trim(&settings.command_path);
        let Installed {
            command,
            bin_directory,
        } = if command_override.is_empty() {
            self.install(&agent, &distribution, environment).await?
        } else {
            let command = self.resolve_executable(command_override, environment).await;
            let command = command.ok_or_else(|| {
                error(
                    "runner_unavailable",
                    format!(
                        "ACP Registry agent {} requires '{command_override}', but it is not available on this provider instance's PATH.",
                        agent.id
                    ),
                )
            })?;
            Installed {
                command,
                bin_directory: None,
            }
        };
        let args = with_cline_thinking(&distribution.args, &agent.id, &command, &settings.thinking);
        let mut variables = environment.clone();
        variables.extend(distribution.env);
        if let Some(directory) = &bin_directory {
            variables = with_preferred_path(&variables, directory, &self.platform);
        }
        if UNPACKING_AGENT_IDS.contains(&agent.id.as_str()) {
            self.set_temp_folder(&mut variables, &self.runtime_temp_dir)?;
        }
        Ok(ResolvedAcpRegistryAgent {
            agent: Some(agent),
            distribution: distribution.kind.to_owned(),
            spawn: AcpSpawnInput {
                command,
                args,
                cwd: cwd.to_owned(),
                env: Some(variables),
                extend_env: None,
                shell: None,
            },
        })
    }

    fn compatible_distribution(
        &self,
        agent: &AcpRegistryAgent,
        preference: AcpRegistryDistributionPreference,
    ) -> Outcome<ResolvedAcpRegistryDistribution> {
        let name = preference_name(preference);
        let distribution = resolve_acp_registry_distribution(agent, name, self.platform_target);
        distribution.ok_or_else(|| {
            let reason = if self.platform_target.is_none() {
                "unsupported_platform"
            } else {
                "unsupported_distribution"
            };
            let kind = if name == "auto" { "compatible" } else { name };
            error(
                reason,
                format!(
                    "ACP Registry agent {} has no {kind} distribution for {}-{}.",
                    agent.id, self.platform, self.architecture
                ),
            )
        })
    }

    fn set_temp_folder(&self, variables: &mut Environment, folder: &Path) -> Outcome<()> {
        let folder = folder.to_str().ok_or_else(TempFolder::not_made)?;
        if self.is_windows() {
            // Its names do not differ by their case.
            variables.retain(|name, _| {
                !name.eq_ignore_ascii_case("temp") && !name.eq_ignore_ascii_case("tmp")
            });
            for name in ["TEMP", "TMP"] {
                variables.insert(name.to_owned(), folder.to_owned());
            }
        } else {
            variables.insert("TMPDIR".to_owned(), folder.to_owned());
        }
        Ok(())
    }

    /// The temporary folder that one start of an agent gets, which has to stay for as long as its
    /// process runs. `None` for an agent that does not unpack itself.
    fn own_temp_folder(&self, variables: &mut Environment) -> Outcome<Option<TempFolder>> {
        let name = if self.is_windows() { "TEMP" } else { "TMPDIR" };
        let shared = self.runtime_temp_dir.to_str();
        if shared.is_none() || variables.get(name).map(String::as_str) != shared {
            return Ok(None);
        }
        let folder = TempFolder::make(&self.runtime_temp_dir)?;
        self.set_temp_folder(variables, &folder.path)?;
        Ok(Some(folder))
    }

    /// `resolve`, with the folder that has to stay for as long as the agent runs.
    pub async fn resolve_with_folder(
        &self,
        settings: &AcpRegistrySettings,
        cwd: &str,
        environment: &Environment,
    ) -> Outcome<(ResolvedAcpRegistryAgent, Option<TempFolder>)> {
        let mut agent = self.resolve_to_start(settings, cwd, environment).await?;
        let folder = self.own_temp_folder(agent.spawn.env.get_or_insert_default())?;
        Ok((agent, folder))
    }

    /// `resolve` for an agent that starts any number of times, or never: an agent that unpacks
    /// itself gets a folder with each start, from [`AgentRuntimes`] or [`AgentPty`].
    pub async fn resolve_to_start(
        &self,
        settings: &AcpRegistrySettings,
        cwd: &str,
        environment: &Environment,
    ) -> Outcome<ResolvedAcpRegistryAgent> {
        if settings.source != "registry" {
            return self.resolve_local(settings, cwd, environment).await;
        }
        let index = self.load_index().await?;
        let failed = match self.resolve_in(&index, settings, cwd, environment).await {
            Err(error) if error.reason == "download_failed" => error,
            resolved => return resolved,
        };
        // The cached index may name a version whose archive is gone.
        let Ok(latest) = self.refresh_index().await else {
            return Err(failed);
        };
        let version_in = |index: &Agents| {
            let agent_id = js_trim(&settings.agent_id);
            let agent = index.iter().find(|agent| agent.id == agent_id);
            agent.map(|agent| agent.version.clone())
        };
        if version_in(&latest) == version_in(&index) {
            return Err(failed);
        }
        self.resolve_in(&latest, settings, cwd, environment).await
    }

    /// Moves what a previous server left aside, so that the slow deletion cannot touch the folders
    /// of this one. Call it before anything resolves an agent.
    pub async fn sweep_temp_folders(&self) {
        let root = self.runtime_temp_dir.clone();
        let retired = tokio::task::spawn_blocking(move || retire(&root)).await;
        let Ok(Ok(retired)) = retired else {
            return;
        };
        tokio::task::spawn_blocking(move || {
            for folder in retired {
                if remove_folder(&folder).is_err() {
                    tracing::warn!("Could not remove leftover ACP agent temp files.");
                }
            }
        });
    }
}

/// `isReferenced`.
fn is_referenced(agent_id: &str, settings: &Value) -> bool {
    let instances = settings["providerInstances"].as_object();
    instances.into_iter().flatten().any(|(_, instance)| {
        let config = &instance["config"];
        instance["driver"] == "acpRegistry"
            && config["source"] != "local"
            && config["source"] != "m3-native"
            && config["agentId"].as_str().map(js_trim) == Some(agent_id)
    })
}

/// Only the base is resolved, so that `..` after a link still means what it means to the system.
fn absolute_command(command: String) -> String {
    if Path::new(&command).has_root() {
        return command;
    }
    let drive = command
        .get(..2)
        .filter(|drive| cfg!(windows) && drive.ends_with(':'))
        .unwrap_or_default();
    let base = if drive.is_empty() {
        None
    } else {
        let base = std::path::absolute(drive).ok();
        base.and_then(|base| base.into_os_string().into_string().ok())
    };
    let base = base.unwrap_or_else(host_process::working_directory);
    format!("{base}{MAIN_SEPARATOR}{}", &command[drive.len()..])
}

fn remove_folder(folder: &Path) -> io::Result<()> {
    match fs::remove_dir_all(folder) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

/// Returns the folders that can go.
fn retire(root: &Path) -> io::Result<Vec<PathBuf>> {
    let (Some(parent), Some(name)) = (root.parent(), root.file_name()) else {
        return Ok(Vec::new());
    };
    let prefix = format!("{}.old-", name.to_string_lossy());
    if fs::exists(root)? {
        let aside = tempfile::Builder::new().prefix(&prefix).tempdir_in(parent);
        let moved = aside.and_then(|aside| fs::rename(root, aside.keep().join("runtime")));
        if moved.is_err() {
            remove_folder(root)?;
        }
    }
    let entries = fs::read_dir(parent)?.flatten();
    Ok(entries
        .filter(|entry| entry.file_name().to_string_lossy().starts_with(&prefix))
        .map(|entry| entry.path())
        .collect())
}

/// Where an agent unpacks itself on every launch, which it cannot clean up when it is killed.
/// Removed on drop; the next start of the server removes what is still in use then.
#[derive(Debug)]
pub struct TempFolder {
    path: PathBuf,
    /// The thread that drops it may be none of the runtime's.
    runtime: Option<Handle>,
}

impl TempFolder {
    fn not_made() -> AcpRegistryError {
        install_failed("Could not create a temp directory for the ACP agent.")
    }

    fn make(root: &Path) -> Outcome<Self> {
        let made = fs::create_dir_all(root)
            .and_then(|()| tempfile::Builder::new().prefix("run-").tempdir_in(root));
        let folder = made.map_err(|_| Self::not_made())?;
        Ok(Self {
            path: folder.keep(),
            runtime: Handle::try_current().ok(),
        })
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let folder = std::mem::take(&mut self.path);
        let Some(runtime) = self.runtime.take() else {
            let _ = remove_folder(&folder);
            return;
        };
        runtime.spawn(async move {
            for _ in 0..=REMOVE_RETRY_COUNT {
                let removing = folder.clone();
                let removed = tokio::task::spawn_blocking(move || remove_folder(&removing));
                if matches!(removed.await, Ok(Ok(()))) {
                    return;
                }
                tokio::time::sleep(REMOVE_RETRY_DELAY).await;
            }
            tracing::warn!("Could not remove an ACP agent temp directory.");
        });
    }
}

impl AcpRegistryCatalog for Catalog {
    fn resolve<'a>(
        &'a self,
        settings: &'a AcpRegistrySettings,
        cwd: &'a str,
        environment: &'a Environment,
    ) -> BoxFuture<'a, Outcome<ResolvedAcpRegistryAgent>> {
        self.resolve_to_start(settings, cwd, environment).boxed()
    }
}

impl AcpRegistryAuthCatalog for Catalog {
    fn inspect<'a>(
        &'a self,
        settings: &'a AcpRegistrySettings,
        environment: &'a Environment,
    ) -> BoxFuture<'a, Outcome<AcpRegistryInspection>> {
        self.inspect_agent(settings, environment).boxed()
    }
}

/// Starts the agents that [`Catalog`] resolved. The folder of one goes when its process ends, or
/// when it does not start.
pub struct AgentRuntimes {
    pub catalog: Arc<Catalog>,
    pub host: AcpProcessHost,
}

impl AgentRuntimes {
    /// The host for one start of `spawn`.
    fn host_for(&self, spawn: &mut AcpSpawnInput) -> Outcome<AcpProcessHost> {
        let mut host = self.host.clone();
        let variables = spawn.env.as_mut();
        let folder = variables.map(|variables| self.catalog.own_temp_folder(variables));
        if let Some(folder) = folder.transpose()?.flatten() {
            let watch = host.process_watch.take();
            let folder = Mutex::new(Some(folder));
            let watch: AcpProcessWatch = Arc::new(move |pid| {
                let watched = watch.as_ref().map(|watch| watch(pid));
                Box::new((watched, lock(&folder).take()))
            });
            host.process_watch = Some(watch);
        }
        Ok(host)
    }

    #[allow(clippy::result_large_err)]
    fn runtimes(
        &self,
        options: &mut AcpSessionRuntimeOptions,
    ) -> Result<AcpRegistryRuntimes, AcpError> {
        let host = self.host_for(&mut options.spawn);
        host.map(AcpRegistryRuntimes::new).map_err(|error| {
            let detail = Some(error.detail.clone());
            AcpError {
                tag: "AcpTransportError".to_owned(),
                code: None,
                message: error.detail,
                detail,
                reply: None,
            }
        })
    }

    /// For the agents of threads.
    pub fn session_runtimes(self) -> AcpSessionRuntimeLayer {
        Arc::new(move |mut options| {
            let host = self.host_for(&mut options.spawn);
            async move {
                let host = host.map_err(|error| ThreadAcpError::transport(&error.detail, ""))?;
                make_acp_session_runtime(options, &host).await
            }
            .boxed()
        })
    }
}

impl AcpSessionRuntimeFactory for AgentRuntimes {
    fn build(
        &self,
        mut options: AcpSessionRuntimeOptions,
    ) -> BoxFuture<'_, Result<Arc<dyn AcpSessionRuntime>, AcpError>> {
        let runtimes = self.runtimes(&mut options);
        async move { AcpSessionRuntimeFactory::build(&runtimes?, options).await }.boxed()
    }
}

impl AcpAuthRuntimeFactory for AgentRuntimes {
    fn build(
        &self,
        mut options: AcpSessionRuntimeOptions,
    ) -> BoxFuture<'_, Result<Arc<dyn Runtime>, AcpError>> {
        let runtimes = self.runtimes(&mut options);
        async move { AcpAuthRuntimeFactory::build(&runtimes?, options).await }.boxed()
    }
}

/// What [`AgentRuntimes`] is for a sign-in that runs in a terminal.
pub struct AgentPty {
    pub catalog: Arc<Catalog>,
    pub pty: Arc<dyn PtyAdapter>,
}

struct AgentPtyProcess {
    process: Box<dyn PtyProcess>,
    folder: Arc<Mutex<Option<TempFolder>>>,
}

impl PtyAdapter for AgentPty {
    fn spawn(&self, input: &PtySpawnInput) -> Result<Box<dyn PtyProcess>, PtySpawnError> {
        let mut input = input.clone();
        let folder = self.catalog.own_temp_folder(&mut input.env);
        let folder = folder.map_err(|error| PtySpawnError {
            tag: "PtySpawnError".to_owned(),
            adapter: "the terminal host".to_owned(),
            shell: Some(input.shell.clone()),
            attempted_shells: None,
            cause: Some(json!(error.detail)),
        })?;
        Ok(Box::new(AgentPtyProcess {
            process: self.pty.spawn(&input)?,
            folder: Arc::new(Mutex::new(folder)),
        }))
    }
}

impl PtyProcess for AgentPtyProcess {
    fn pid(&self) -> i64 {
        self.process.pid()
    }

    fn write(&self, data: &[u8]) {
        self.process.write(data);
    }

    fn resize(&self, cols: u16, rows: u16) {
        self.process.resize(cols, rows);
    }

    fn kill(&self, signal: Option<&str>) {
        self.process.kill(signal);
    }

    fn on_data(&self, callback: Box<dyn Fn(Vec<u8>) + Send + Sync>) -> Box<dyn Fn() + Send + Sync> {
        self.process.on_data(callback)
    }

    fn on_exit(
        &self,
        callback: Box<dyn Fn(PtyExitEvent) + Send + Sync>,
    ) -> Box<dyn Fn() + Send + Sync> {
        let folder = Arc::clone(&self.folder);
        self.process.on_exit(Box::new(move |event| {
            drop(lock(&folder).take());
            callback(event);
        }))
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "acp_registry_catalog_tests.rs"]
pub(crate) mod tests;
