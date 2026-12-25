#![allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]

//! Port of `apps/server/src/environment/ServerEnvironment.ts`.

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::num::NonZeroU64;
use std::path::Path;
use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use ortres_types::server::{
    ServerGetConfigSuccessEnvironment, ServerGetConfigSuccessEnvironmentCapabilities,
    ServerGetConfigSuccessEnvironmentCapabilitiesFileAttachments,
    ServerGetConfigSuccessEnvironmentCapabilitiesServerSelfUpdate,
    ServerGetConfigSuccessEnvironmentPlatform, ServerGetConfigSuccessEnvironmentPlatformArch,
    ServerGetConfigSuccessEnvironmentPlatformOs,
};
use serde_json::{Map, Value};

use crate::auth_server_secret_store::ServerSecretStore;
use crate::cli::invocation::{
    HostProcess as InvocationHostProcess, ServerInstallation, resolve_server_installation,
};
use crate::cloud::config::{
    PUBLISH_AGENT_ACTIVITY_SECRET, RELAY_ENVIRONMENT_CREDENTIAL_SECRET, RELAY_URL_SECRET,
    is_agent_activity_publishing_enabled_value,
};
use crate::cloud::environment_keys::bytes_to_string;
use crate::cloud::self_update::resolve_server_self_update_capability;
use crate::cloud::service_launcher_client::{
    ServiceLauncherClientError, ServiceLauncherProcess, resolve_service_launcher_mode,
};
use crate::cloud::service_preflight::database_migration_head;
use crate::process_runner::ProcessRunner;
use crate::server_environment_label::{
    ResolveServerEnvironmentLabelInput, resolve_server_environment_label,
};
use crate::server_environment_machine::detect_server_environment_machine_kind;
use crate::speech::platform::is_speech_platform_supported;

const ORCHESTRATION_PROTOCOL_VERSION: i64 = 2;
const PROVIDER_SEND_TURN_MAX_FILE_BYTES: u64 = 50 * 1024 * 1024;

/// The `ServerConfig` fields from `apps/server/src/config.ts` that `ServerEnvironment` reads.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub environment_id_path: String,
    pub state_dir: String,
    pub cwd: String,
    pub mode: String,
    pub db_path: String,
    pub desktop_app_update: Option<bool>,
    pub desktop_host_control_fd: Option<i32>,
}

/// The `HostProcess` references `ServerEnvironment` reads.
#[derive(Debug, Clone)]
pub struct ServerEnvironmentHost {
    pub environment: HashMap<String, String>,
    pub platform: String,
    pub architecture: String,
    pub linux_libc: Option<String>,
    pub hostname: String,
    pub executable_path: String,
    pub arguments: Vec<String>,
    pub is_executable: bool,
    pub invoked_as: String,
    pub working_directory: String,
    pub home_directory: String,
    pub version: String,
}

/// `ServerEnvironmentIdPersistenceError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerEnvironmentIdPersistenceError {
    pub operation: &'static str,
    pub environment_id_path: String,
    pub cause: Option<String>,
}

impl ServerEnvironmentIdPersistenceError {
    pub fn message(&self) -> String {
        if self.operation == "initialize" {
            format!(
                "Server environment ID file is missing or empty after initialization at '{}'.",
                self.environment_id_path
            )
        } else {
            format!(
                "Server environment ID {} failed at '{}'.",
                self.operation, self.environment_id_path
            )
        }
    }
}

impl fmt::Display for ServerEnvironmentIdPersistenceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for ServerEnvironmentIdPersistenceError {}

/// `ServerEnvironment`.
pub struct ServerEnvironment {
    environment_id: String,
    descriptor: ServerGetConfigSuccessEnvironment,
    secrets: Arc<ServerSecretStore>,
}

impl ServerEnvironment {
    pub fn get_environment_id(&self) -> String {
        self.environment_id.clone()
    }

    pub fn get_descriptor(&self) -> ServerGetConfigSuccessEnvironment {
        let mut descriptor = self.descriptor.clone();
        descriptor.capabilities.agent_activity_publishing =
            Some(read_agent_activity_publishing_active(&self.secrets));
        descriptor
    }
}

/// `ServerEnvironmentIdentity`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerEnvironmentIdentity {
    environment_id: String,
}

impl ServerEnvironmentIdentity {
    pub fn get_environment_id(&self) -> String {
        self.environment_id.clone()
    }
}

/// The error channel of `layer`: `makeIdentity` or `resolveServiceLauncherMode`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEnvironmentError {
    Persistence(ServerEnvironmentIdPersistenceError),
    ServiceLauncher(ServiceLauncherClientError),
}

impl fmt::Display for ServerEnvironmentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Persistence(error) => error.fmt(formatter),
            Self::ServiceLauncher(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ServerEnvironmentError {}

impl From<ServerEnvironmentIdPersistenceError> for ServerEnvironmentError {
    fn from(error: ServerEnvironmentIdPersistenceError) -> Self {
        Self::Persistence(error)
    }
}

impl From<ServiceLauncherClientError> for ServerEnvironmentError {
    fn from(error: ServiceLauncherClientError) -> Self {
        Self::ServiceLauncher(error)
    }
}

/// `platformOs`.
pub fn platform_os(platform: &str) -> ServerGetConfigSuccessEnvironmentPlatformOs {
    match platform {
        "darwin" => ServerGetConfigSuccessEnvironmentPlatformOs::Darwin,
        "linux" => ServerGetConfigSuccessEnvironmentPlatformOs::Linux,
        "win32" => ServerGetConfigSuccessEnvironmentPlatformOs::Windows,
        _ => ServerGetConfigSuccessEnvironmentPlatformOs::Unknown,
    }
}

/// `platformArch`.
pub fn platform_arch(architecture: &str) -> ServerGetConfigSuccessEnvironmentPlatformArch {
    match architecture {
        "arm64" => ServerGetConfigSuccessEnvironmentPlatformArch::Arm64,
        "x64" => ServerGetConfigSuccessEnvironmentPlatformArch::X64,
        _ => ServerGetConfigSuccessEnvironmentPlatformArch::Other,
    }
}

/// The `FileSystem` operations `makeIdentity` reads.
trait FileSystem: Send + Sync {
    fn exists(&self, path: String) -> BoxFuture<'static, Result<bool, io::Error>>;
    fn read_file_string(&self, path: String) -> BoxFuture<'static, Result<String, io::Error>>;
    fn make_temp_file_scoped(
        &self,
        directory: String,
        prefix: String,
    ) -> BoxFuture<'static, Result<String, io::Error>>;
    fn write_file_string(
        &self,
        path: String,
        contents: String,
    ) -> BoxFuture<'static, Result<(), io::Error>>;
    fn link(&self, from: String, to: String) -> BoxFuture<'static, Result<(), io::Error>>;
    fn remove(&self, path: String) -> BoxFuture<'static, Result<(), io::Error>>;
    fn copy_file(&self, from: String, to: String) -> BoxFuture<'static, Result<(), io::Error>>;
    fn rename(&self, from: String, to: String) -> BoxFuture<'static, Result<(), io::Error>>;
}

struct HostFileSystem;

impl FileSystem for HostFileSystem {
    fn exists(&self, path: String) -> BoxFuture<'static, Result<bool, io::Error>> {
        Box::pin(async move { tokio::fs::try_exists(path).await })
    }

    fn read_file_string(&self, path: String) -> BoxFuture<'static, Result<String, io::Error>> {
        Box::pin(async move { tokio::fs::read_to_string(path).await })
    }

    fn make_temp_file_scoped(
        &self,
        directory: String,
        prefix: String,
    ) -> BoxFuture<'static, Result<String, io::Error>> {
        Box::pin(async move {
            let file = tempfile::Builder::new()
                .prefix(&prefix)
                .tempfile_in(directory)?;
            let path = file.into_temp_path().keep().map_err(|error| error.error)?;
            Ok(path.to_string_lossy().into_owned())
        })
    }

    fn write_file_string(
        &self,
        path: String,
        contents: String,
    ) -> BoxFuture<'static, Result<(), io::Error>> {
        Box::pin(async move { tokio::fs::write(path, contents).await })
    }

    fn link(&self, from: String, to: String) -> BoxFuture<'static, Result<(), io::Error>> {
        Box::pin(async move { tokio::fs::hard_link(from, to).await })
    }

    fn remove(&self, path: String) -> BoxFuture<'static, Result<(), io::Error>> {
        Box::pin(async move { tokio::fs::remove_file(path).await })
    }

    fn copy_file(&self, from: String, to: String) -> BoxFuture<'static, Result<(), io::Error>> {
        Box::pin(async move { tokio::fs::copy(from, to).await.map(|_| ()) })
    }

    fn rename(&self, from: String, to: String) -> BoxFuture<'static, Result<(), io::Error>> {
        Box::pin(async move { tokio::fs::rename(from, to).await })
    }
}

/// The `SecureRandom.uuidV4` operation `makeIdentity` reads.
trait SecureRandom: Send + Sync {
    fn uuid_v4(&self) -> BoxFuture<'static, String>;
}

struct HostSecureRandom;

impl SecureRandom for HostSecureRandom {
    fn uuid_v4(&self) -> BoxFuture<'static, String> {
        Box::pin(async { uuid::Uuid::new_v4().to_string() })
    }
}

fn file_exists(path: &str) -> Result<bool, String> {
    Path::new(path)
        .try_exists()
        .map_err(|error| error.to_string())
}

fn read_file_string(path: &str) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|error| error.to_string())
}

fn read_agent_activity_publishing_active(secrets: &ServerSecretStore) -> bool {
    let read_secret_string = |name: &str| {
        secrets
            .get(name)
            .ok()
            .flatten()
            .map(|bytes| bytes_to_string(&bytes))
    };
    let enabled = read_secret_string(PUBLISH_AGENT_ACTIVITY_SECRET);
    let url = read_secret_string(RELAY_URL_SECRET);
    let environment_credential = read_secret_string(RELAY_ENVIRONMENT_CREDENTIAL_SECRET);
    is_agent_activity_publishing_enabled_value(enabled.as_deref())
        && url.is_some_and(|url| !url.is_empty())
        && environment_credential.is_some_and(|credential| !credential.is_empty())
}

async fn read_persisted_environment_id(
    file_system: &Arc<dyn FileSystem>,
    config: &ServerConfig,
) -> Result<Option<String>, ServerEnvironmentIdPersistenceError> {
    let path = &config.environment_id_path;
    let exists = file_system.exists(path.clone()).await.map_err(|cause| {
        ServerEnvironmentIdPersistenceError {
            operation: "check",
            environment_id_path: path.clone(),
            cause: Some(cause.to_string()),
        }
    })?;
    if !exists {
        return Ok(None);
    }

    let raw = file_system
        .read_file_string(path.clone())
        .await
        .map(|value| js_trim(&value).to_owned())
        .map_err(|cause| ServerEnvironmentIdPersistenceError {
            operation: "read",
            environment_id_path: path.clone(),
            cause: Some(cause.to_string()),
        })?;

    Ok((!raw.is_empty()).then_some(raw))
}

async fn persist_environment_id(
    file_system: &Arc<dyn FileSystem>,
    config: &ServerConfig,
    value: &str,
    mode: &str,
) -> Result<(), ServerEnvironmentIdPersistenceError> {
    let write_error = |cause: io::Error| ServerEnvironmentIdPersistenceError {
        operation: "write",
        environment_id_path: config.environment_id_path.clone(),
        cause: Some(cause.to_string()),
    };
    let destination_path = if mode == "recover" {
        format!("{}.recovery", config.environment_id_path)
    } else {
        config.environment_id_path.clone()
    };
    let temp_path = file_system
        .make_temp_file_scoped(config.state_dir.clone(), ".environment-id-".to_owned())
        .await
        .map_err(write_error)?;
    let result = async {
        file_system
            .write_file_string(temp_path.clone(), format!("{value}\n"))
            .await?;
        // Publish the completed file without replacing an ID created by another process.
        match file_system
            .link(temp_path.clone(), destination_path.clone())
            .await
        {
            Ok(()) => {}
            Err(cause) if cause.kind() == io::ErrorKind::AlreadyExists => {}
            Err(cause) => return Err(cause),
        }
        if mode == "recover" {
            // Keep the recovery ID so delayed initializers also publish the same winner.
            file_system.remove(temp_path.clone()).await?;
            file_system
                .copy_file(destination_path.clone(), temp_path.clone())
                .await?;
            file_system
                .rename(temp_path.clone(), config.environment_id_path.clone())
                .await?;
        }
        Ok(())
    }
    .await;
    let _ = file_system.remove(temp_path).await;
    result.map_err(write_error)
}

async fn make_identity_with(
    config: &ServerConfig,
    file_system: Arc<dyn FileSystem>,
    random: Arc<dyn SecureRandom>,
) -> Result<ServerEnvironmentIdentity, ServerEnvironmentIdPersistenceError> {
    let environment_id =
        if let Some(persisted) = read_persisted_environment_id(&file_system, config).await? {
            persisted
        } else {
            let generated = random.uuid_v4().await;
            persist_environment_id(&file_system, config, &generated, "create").await?;
            let mut winner = read_persisted_environment_id(&file_system, config).await?;
            if winner.is_none() {
                persist_environment_id(&file_system, config, &generated, "recover").await?;
                winner = read_persisted_environment_id(&file_system, config).await?;
            }
            match winner {
                Some(winner) => winner,
                None => {
                    return Err(ServerEnvironmentIdPersistenceError {
                        operation: "initialize",
                        environment_id_path: config.environment_id_path.clone(),
                        cause: None,
                    });
                }
            }
        };
    Ok(ServerEnvironmentIdentity { environment_id })
}

/// `makeIdentity`.
pub async fn make_identity(
    config: &ServerConfig,
) -> Result<ServerEnvironmentIdentity, ServerEnvironmentIdPersistenceError> {
    make_identity_with(config, Arc::new(HostFileSystem), Arc::new(HostSecureRandom)).await
}

/// `layerIdentity`.
pub async fn layer_identity(
    config: &ServerConfig,
) -> Result<ServerEnvironmentIdentity, ServerEnvironmentIdPersistenceError> {
    make_identity(config).await
}

fn self_update_capability(
    server_self_update: Option<&'static str>,
) -> Option<ServerGetConfigSuccessEnvironmentCapabilitiesServerSelfUpdate> {
    match server_self_update {
        Some("boot-service") => {
            Some(ServerGetConfigSuccessEnvironmentCapabilitiesServerSelfUpdate::BootService)
        }
        Some("respawn") => {
            Some(ServerGetConfigSuccessEnvironmentCapabilitiesServerSelfUpdate::Respawn)
        }
        Some("desktop-managed") => {
            Some(ServerGetConfigSuccessEnvironmentCapabilitiesServerSelfUpdate::DesktopManaged)
        }
        _ => None,
    }
}

/// `make`.
pub async fn make(
    config: &ServerConfig,
    secrets: Arc<ServerSecretStore>,
    identity: &ServerEnvironmentIdentity,
    host: &ServerEnvironmentHost,
    process_runner: &ProcessRunner,
    launcher_process: &dyn ServiceLauncherProcess,
) -> Result<ServerEnvironment, ServiceLauncherClientError> {
    let environment_id = identity.get_environment_id();
    let cwd_base_name = Path::new(&config.cwd)
        .file_name()
        .map(|name| js_trim(&name.to_string_lossy()).to_owned())
        .unwrap_or_default();
    let label = resolve_server_environment_label(
        &ResolveServerEnvironmentLabelInput { cwd_base_name },
        &host.platform,
        &host.hostname,
        &host.environment,
        &file_exists,
        &read_file_string,
        process_runner,
    )
    .await;
    let machine = detect_server_environment_machine_kind(
        &host.platform,
        &host.environment,
        process_runner,
        &read_file_string,
    )
    .await;
    let launcher_managed =
        resolve_service_launcher_mode(launcher_process, &host.environment, &host.version)?;
    let server_self_update =
        resolve_server_self_update_capability(config.mode == "desktop", launcher_managed);
    let cli_host = InvocationHostProcess {
        environment: host.environment.clone(),
        platform: host.platform.clone(),
        executable_path: host.executable_path.clone(),
        arguments: host.arguments.clone(),
        is_executable: host.is_executable,
        invoked_as: host.invoked_as.clone(),
        working_directory: host.working_directory.clone(),
        home_directory: host.home_directory.clone(),
        version: host.version.clone(),
    };
    let server_installation: Option<ServerInstallation> = if server_self_update.is_none() {
        resolve_server_installation(&cli_host)
    } else {
        None
    };
    // The desktop reports whether it can install updates; requests travel over its control fd.
    let desktop_app_update = server_self_update == Some("desktop-managed")
        && config.desktop_app_update == Some(true)
        && config.desktop_host_control_fd.is_some();
    let database_migration = database_migration_head(&config.db_path);
    let max_upload_bytes =
        NonZeroU64::new(PROVIDER_SEND_TURN_MAX_FILE_BYTES).unwrap_or(NonZeroU64::MIN);
    let capabilities = ServerGetConfigSuccessEnvironmentCapabilities {
        access_token_renewal: Some(true),
        agent_activity_publishing: None,
        attachment_uploads: Some(true),
        cloud_voice_transcription: Some(true),
        command_output_streaming: Some(true),
        connection_probe: Some(true),
        database_storage: Some(true),
        desktop_app_channel_switch: desktop_app_update.then_some(true),
        desktop_app_update: desktop_app_update.then_some(true),
        environment_icon: Some(true),
        environment_themes: Some(true),
        fast_worktree_checkout: (host.platform == "darwin").then_some(true),
        file_attachments: Some(
            ServerGetConfigSuccessEnvironmentCapabilitiesFileAttachments {
                max_upload_bytes,
                extra: Map::new(),
            },
        ),
        fresh_context: Some(true),
        ignored_file_listing: Some(true),
        ignored_file_search: Some(true),
        inline_message_context: Some(true),
        issue_linked_threads: Some(true),
        issue_tracker_accounts: Some(true),
        issues: Some(true),
        link_client_pairing: Some(true),
        link_fence: Some(true),
        link_pairing_for_link: Some(true),
        link_thread_stream: Some(true),
        linked_thread_refreshes: Some(true),
        local_server_stop: (host.platform != "win32").then_some(true),
        mcp_approval_codes: Some(true),
        mcp_hosted_approval: Some(true),
        mcp_mode_limit_header: Some(true),
        model_catalog_refresh: Some(true),
        npm_release_lookup: Some(true),
        one_time_schedules: Some(true),
        peer_link_pairing_codes: Some(true),
        peer_links: Some(true),
        preview_tunnel_setting: Some(true),
        project_clone_tracking: Some(true),
        project_organization: Some(true),
        project_provider_instance_overrides: Some(true),
        project_settings_overrides: Some(true),
        project_worktree_cleanup: Some(true),
        provider_workspace_snapshots_on_demand: Some(true),
        pull_request_checks: Some(true),
        pull_request_stack_actions: Some(true),
        pull_requests: Some(true),
        question_attachments: Some(true),
        repository_identity: Some(Some(true)),
        required_worktree_bootstrap: Some(true),
        scheduled_task_thread_modes: Some(true),
        secret_source_check: Some(true),
        server_browser: Some(true),
        server_installation: server_installation
            .and_then(|installation| serde_json::to_value(&installation).ok()),
        server_resolved_command_context: Some(true),
        server_self_update: self_update_capability(server_self_update),
        server_self_update_progress: (server_self_update == Some("boot-service")
            || desktop_app_update)
            .then_some(true),
        server_update_staging: (server_self_update == Some("boot-service")).then_some(true),
        server_update_thread_continuation: None,
        settled_worktree_cleanup: Some(true),
        shell_older_settled: Some(true),
        shell_thread_families: Some(true),
        side_chats: Some(true),
        storage_cleanup: Some(true),
        storage_cleanup_run: Some(true),
        thread_active_reorder: Some(true),
        thread_auto_settle_opt_out: Some(true),
        thread_auto_settlement: Some(true),
        thread_auto_settlement_scope: Some(true),
        thread_force_stop: Some(true),
        thread_pin_reorder: Some(true),
        thread_pinning: Some(true),
        thread_project_from_scratch: Some(true),
        thread_pull_request_linking: Some(true),
        thread_pull_request_watch: Some(true),
        thread_pull_requests: Some(true),
        thread_restart_continuation: Some(true),
        thread_settlement: Some(true),
        thread_snooze: Some(true),
        thread_stop: Some(true),
        thread_title_regeneration: Some(true),
        thread_visited_tracking: Some(true),
        triage: Some(true),
        usage_limit_sources: Some(true),
        usage_model_aliases: Some(true),
        usage_price_overrides: Some(true),
        vcs_branch_status: Some(true),
        voice_transcription: Some(is_speech_platform_supported(
            &host.platform,
            &host.architecture,
            host.linux_libc.as_deref(),
        )),
        worktrees_directory: Some(true),
        extra: Map::new(),
    };
    let descriptor = ServerGetConfigSuccessEnvironment {
        environment_id: environment_id.clone(),
        label,
        platform: ServerGetConfigSuccessEnvironmentPlatform {
            os: platform_os(&host.platform),
            arch: platform_arch(&host.architecture),
            machine: machine.map(Value::String),
            extra: Map::new(),
        },
        server_version: host.version.clone(),
        orchestration_protocol_version: Some(ORCHESTRATION_PROTOCOL_VERSION),
        database_migration,
        capabilities,
        extra: Map::new(),
    };
    Ok(ServerEnvironment {
        environment_id,
        descriptor,
        secrets,
    })
}

async fn layer_with(
    config: &ServerConfig,
    secrets: Arc<ServerSecretStore>,
    host: &ServerEnvironmentHost,
    process_runner: &ProcessRunner,
    launcher_process: &dyn ServiceLauncherProcess,
    file_system: Arc<dyn FileSystem>,
    random: Arc<dyn SecureRandom>,
) -> Result<ServerEnvironment, ServerEnvironmentError> {
    let identity = make_identity_with(config, file_system, random)
        .await
        .map_err(ServerEnvironmentError::Persistence)?;
    make(
        config,
        secrets,
        &identity,
        host,
        process_runner,
        launcher_process,
    )
    .await
    .map_err(ServerEnvironmentError::ServiceLauncher)
}

/// `layer`.
pub async fn layer(
    config: &ServerConfig,
    secrets: Arc<ServerSecretStore>,
    host: &ServerEnvironmentHost,
    launcher_process: &dyn ServiceLauncherProcess,
) -> Result<ServerEnvironment, ServerEnvironmentError> {
    let process_runner = crate::process_runner::make(
        Arc::new(crate::process::node_child_process_spawner::NodeChildProcessSpawner::default()),
        &host.platform,
        host.environment.clone(),
        None,
    );
    layer_with(
        config,
        secrets,
        host,
        &process_runner,
        launcher_process,
        Arc::new(HostFileSystem),
        Arc::new(HostSecureRandom),
    )
    .await
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};

    use futures::future::BoxFuture;
    use ortres_shared::host_process::{LinuxLibc, architecture, linux_libc, platform};
    use serde_json::json;
    use tokio::sync::{mpsc, watch};

    use crate::cloud::service_launcher_client::{SendFuture, ServiceLauncherProcessEvent};
    use crate::cloud::service_protocol::ServiceLauncherChildMessage;
    use crate::process_runner::ChildProcessHandle;

    fn path_string(path: &Path) -> String {
        let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let text = real.to_string_lossy();
        if let Some(share) = text.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{share}")
        } else {
            text.strip_prefix(r"\\?\").unwrap_or(&text).to_owned()
        }
    }

    fn temp_base_dir(prefix: &str) -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix(prefix)
            .tempdir()
            .expect("temp dir")
    }

    fn make_server_config(base_dir: &str) -> ServerConfig {
        let state_dir = format!("{base_dir}/userdata");
        let db_path = format!("{state_dir}/statev2.sqlite");
        std::fs::create_dir_all(&state_dir).expect("state dir");
        ServerConfig {
            environment_id_path: format!("{state_dir}/environment-id"),
            state_dir,
            cwd: std::env::current_dir()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            mode: "web".to_owned(),
            db_path,
            desktop_app_update: None,
            desktop_host_control_fd: None,
        }
    }

    fn current_linux_libc() -> Option<String> {
        Some(
            match linux_libc() {
                LinuxLibc::Gnu => "gnu",
                LinuxLibc::Musl => "musl",
            }
            .to_owned(),
        )
    }

    fn make_host(
        host_platform: &str,
        host_architecture: &str,
        linux_libc: Option<&str>,
    ) -> ServerEnvironmentHost {
        let cwd = std::env::current_dir()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        ServerEnvironmentHost {
            environment: HashMap::new(),
            platform: host_platform.to_owned(),
            architecture: host_architecture.to_owned(),
            linux_libc: linux_libc.map(str::to_owned),
            hostname: "test-host".to_owned(),
            executable_path: "node".to_owned(),
            arguments: vec!["node".to_owned()],
            is_executable: false,
            invoked_as: "node".to_owned(),
            working_directory: cwd.clone(),
            home_directory: cwd,
            version: "1.1.0".to_owned(),
        }
    }

    fn local_host(linux_libc: Option<String>) -> ServerEnvironmentHost {
        make_host(platform(), architecture(), linux_libc.as_deref())
    }

    struct FailingSpawner;

    impl crate::process_runner::ChildProcessSpawner for FailingSpawner {
        fn spawn(
            &self,
            _command: String,
            _args: Vec<String>,
            _cwd: Option<String>,
            _env: Option<HashMap<String, String>>,
            _extend_env: bool,
            _shell: bool,
            _force_kill_after_ms: u64,
        ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
            Box::pin(async { Err(Value::String("spawn failed".to_owned())) })
        }
    }

    fn test_runner(host_platform: &str) -> ProcessRunner {
        crate::process_runner::make(
            Arc::new(FailingSpawner),
            host_platform,
            HashMap::new(),
            None,
        )
    }

    struct UnmanagedLauncher;

    impl ServiceLauncherProcess for UnmanagedLauncher {
        fn connected(&self) -> bool {
            false
        }

        fn send(&self, _message: ServiceLauncherChildMessage) -> SendFuture {
            Box::pin(async { Err("unmanaged".to_owned()) })
        }

        fn on(&self) -> mpsc::UnboundedReceiver<ServiceLauncherProcessEvent> {
            let (_sender, receiver) = mpsc::unbounded_channel();
            receiver
        }
    }

    fn open_secrets(config: &ServerConfig) -> Arc<ServerSecretStore> {
        Arc::new(ServerSecretStore::open(format!("{}/secrets", config.state_dir)).expect("secrets"))
    }

    async fn make_environment(
        config: &ServerConfig,
        host: &ServerEnvironmentHost,
        secrets: Arc<ServerSecretStore>,
    ) -> ServerEnvironment {
        layer_with(
            config,
            secrets,
            host,
            &test_runner(&host.platform),
            &UnmanagedLauncher,
            Arc::new(HostFileSystem),
            Arc::new(HostSecureRandom),
        )
        .await
        .expect("server environment")
    }

    #[tokio::test]
    async fn publishes_proven_install_ownership_only_for_manually_updated_servers() {
        let temp = temp_base_dir("t3-server-environment-install-test-");
        let base_dir = path_string(temp.path());
        let prefix = format!("{base_dir}/node");
        let entry = format!("{prefix}/lib/node_modules/t3/dist/bin.mjs");
        std::fs::create_dir_all(format!("{prefix}/lib/node_modules/t3/dist"))
            .expect("dist directory");
        std::fs::create_dir_all(format!("{prefix}/bin")).expect("bin directory");
        std::fs::write(&entry, "").expect("entry");
        std::fs::write(
            format!("{prefix}/lib/node_modules/t3/package.json"),
            r#"{"name":"t3","version":"0.0.45","bin":{"t3":"./dist/bin.mjs"}}"#,
        )
        .expect("manifest");
        let host_platform = platform();
        #[cfg(unix)]
        if host_platform != "win32" {
            std::os::unix::fs::symlink(&entry, format!("{prefix}/bin/t3")).expect("symlink");
        }
        let config = make_server_config(&base_dir);
        let secrets = open_secrets(&config);
        for mode in ["web", "desktop"] {
            let mut mode_config = config.clone();
            mode_config.mode = mode.to_owned();
            let mut host = local_host(current_linux_libc());
            host.arguments = vec!["node".to_owned(), entry.clone()];
            host.is_executable = false;
            host.environment = HashMap::new();
            let environment = make_environment(&mode_config, &host, Arc::clone(&secrets)).await;
            let descriptor = environment.get_descriptor();
            let expected_installation = if mode == "web" && host_platform != "win32" {
                Some(json!({ "kind": "npm-global", "prefix": prefix }))
            } else {
                None
            };
            assert_eq!(
                descriptor.capabilities.server_installation,
                expected_installation
            );
            if mode == "web" {
                assert!(descriptor.capabilities.server_self_update.is_none());
            } else {
                assert!(matches!(
                    descriptor.capabilities.server_self_update.as_ref(),
                    Some(
                        ServerGetConfigSuccessEnvironmentCapabilitiesServerSelfUpdate::DesktopManaged
                    )
                ));
            }
            assert_eq!(descriptor.capabilities.settled_worktree_cleanup, Some(true));
            assert_eq!(descriptor.capabilities.storage_cleanup_run, Some(true));
            assert_eq!(descriptor.capabilities.project_worktree_cleanup, Some(true));
            assert_eq!(descriptor.capabilities.worktrees_directory, Some(true));
            assert_eq!(
                descriptor.capabilities.thread_auto_settlement_scope,
                Some(true)
            );
        }
    }

    async fn run_desktop_update_case(desktop_app_update: bool, advertised: Option<bool>) {
        let temp = temp_base_dir("t3-server-environment-desktop-test-");
        let base_dir = path_string(temp.path());
        let mut config = make_server_config(&base_dir);
        config.mode = "desktop".to_owned();
        config.desktop_host_control_fd = Some(5);
        config.desktop_app_update = Some(desktop_app_update);
        let host = local_host(current_linux_libc());
        let environment = make_environment(&config, &host, open_secrets(&config)).await;
        let capabilities = environment.get_descriptor().capabilities;
        assert!(matches!(
            capabilities.server_self_update.as_ref(),
            Some(ServerGetConfigSuccessEnvironmentCapabilitiesServerSelfUpdate::DesktopManaged)
        ));
        assert_eq!(capabilities.desktop_app_update, advertised);
        assert_eq!(capabilities.desktop_app_channel_switch, advertised);
        assert_eq!(capabilities.server_self_update_progress, advertised);
    }

    #[tokio::test]
    async fn advertises_desktop_app_updates_only_when_the_desktop_can_install_them_false() {
        run_desktop_update_case(false, None).await;
    }

    #[tokio::test]
    async fn advertises_desktop_app_updates_only_when_the_desktop_can_install_them_true() {
        run_desktop_update_case(true, Some(true)).await;
    }

    #[tokio::test]
    async fn names_the_environment_and_its_machine_from_the_overrides() {
        let temp = temp_base_dir("t3-server-environment-override-test-");
        let base_dir = path_string(temp.path());
        let config = make_server_config(&base_dir);
        let mut host = local_host(current_linux_libc());
        host.environment = HashMap::from([
            (
                "ORTRES_ENVIRONMENT_LABEL".to_owned(),
                " MacBook ".to_owned(),
            ),
            (
                "ORTRES_ENVIRONMENT_MACHINE_KIND".to_owned(),
                "laptop".to_owned(),
            ),
        ]);
        let environment = make_environment(&config, &host, open_secrets(&config)).await;
        let descriptor = environment.get_descriptor();
        assert_eq!(descriptor.label, "MacBook");
        assert_eq!(
            descriptor.platform.machine,
            Some(Value::String("laptop".to_owned()))
        );
    }

    async fn run_voice_case(
        host_platform: &str,
        host_architecture: &str,
        libc: Option<&str>,
        supported: bool,
    ) {
        let temp = temp_base_dir("t3-server-environment-speech-test-");
        let base_dir = path_string(temp.path());
        let config = make_server_config(&base_dir);
        let host = make_host(host_platform, host_architecture, libc);
        let environment = make_environment(&config, &host, open_secrets(&config)).await;
        assert_eq!(
            environment
                .get_descriptor()
                .capabilities
                .voice_transcription,
            Some(supported)
        );
    }

    #[tokio::test]
    async fn advertises_voice_transcription_on_darwin_arm64_true() {
        run_voice_case("darwin", "arm64", Some("gnu"), true).await;
    }

    #[tokio::test]
    async fn advertises_voice_transcription_on_linux_x64_true() {
        run_voice_case("linux", "x64", Some("gnu"), true).await;
    }

    #[tokio::test]
    async fn advertises_voice_transcription_on_linux_x64_musl_false() {
        run_voice_case("linux", "x64", Some("musl"), false).await;
    }

    #[tokio::test]
    async fn advertises_voice_transcription_on_win32_arm64_false() {
        run_voice_case("win32", "arm64", Some("gnu"), false).await;
    }

    #[tokio::test]
    async fn advertises_voice_transcription_on_linux_arm_false() {
        run_voice_case("linux", "arm", Some("gnu"), false).await;
    }

    struct ConcurrentState {
        environment_id_path: String,
        remaining: AtomicI32,
        empty_reads: AtomicUsize,
        both_generated: watch::Sender<bool>,
        both_read_empty: watch::Sender<bool>,
        first_initialized: watch::Sender<bool>,
    }

    impl ConcurrentState {
        fn new(environment_id_path: String) -> Self {
            let (both_generated, _) = watch::channel(false);
            let (both_read_empty, _) = watch::channel(false);
            let (first_initialized, _) = watch::channel(false);
            Self {
                environment_id_path,
                remaining: AtomicI32::new(2),
                empty_reads: AtomicUsize::new(0),
                both_generated,
                both_read_empty,
                first_initialized,
            }
        }
    }

    async fn wait_true(mut receiver: watch::Receiver<bool>) {
        if *receiver.borrow() {
            return;
        }
        while receiver.changed().await.is_ok() {
            if *receiver.borrow() {
                return;
            }
        }
    }

    struct ConcurrentFileSystem {
        state: Arc<ConcurrentState>,
    }

    impl FileSystem for ConcurrentFileSystem {
        fn exists(&self, path: String) -> BoxFuture<'static, Result<bool, io::Error>> {
            <HostFileSystem as FileSystem>::exists(&HostFileSystem, path)
        }

        fn read_file_string(&self, path: String) -> BoxFuture<'static, Result<String, io::Error>> {
            let state = Arc::clone(&self.state);
            Box::pin(async move {
                let value =
                    <HostFileSystem as FileSystem>::read_file_string(&HostFileSystem, path.clone())
                        .await?;
                if path == state.environment_id_path
                    && state.remaining.load(Ordering::SeqCst) <= 0
                    && js_trim(&value).is_empty()
                {
                    let read_count = state.empty_reads.fetch_add(1, Ordering::SeqCst) + 1;
                    if read_count == 2 {
                        state.both_read_empty.send_replace(true);
                        wait_true(state.first_initialized.subscribe()).await;
                    } else {
                        wait_true(state.both_read_empty.subscribe()).await;
                    }
                }
                Ok(value)
            })
        }

        fn make_temp_file_scoped(
            &self,
            directory: String,
            prefix: String,
        ) -> BoxFuture<'static, Result<String, io::Error>> {
            <HostFileSystem as FileSystem>::make_temp_file_scoped(
                &HostFileSystem,
                directory,
                prefix,
            )
        }

        fn write_file_string(
            &self,
            path: String,
            contents: String,
        ) -> BoxFuture<'static, Result<(), io::Error>> {
            <HostFileSystem as FileSystem>::write_file_string(&HostFileSystem, path, contents)
        }

        fn link(&self, from: String, to: String) -> BoxFuture<'static, Result<(), io::Error>> {
            <HostFileSystem as FileSystem>::link(&HostFileSystem, from, to)
        }

        fn remove(&self, path: String) -> BoxFuture<'static, Result<(), io::Error>> {
            <HostFileSystem as FileSystem>::remove(&HostFileSystem, path)
        }

        fn copy_file(&self, from: String, to: String) -> BoxFuture<'static, Result<(), io::Error>> {
            <HostFileSystem as FileSystem>::copy_file(&HostFileSystem, from, to)
        }

        fn rename(&self, from: String, to: String) -> BoxFuture<'static, Result<(), io::Error>> {
            <HostFileSystem as FileSystem>::rename(&HostFileSystem, from, to)
        }
    }

    struct ConcurrentRandom {
        state: Arc<ConcurrentState>,
    }

    impl SecureRandom for ConcurrentRandom {
        fn uuid_v4(&self) -> BoxFuture<'static, String> {
            let state = Arc::clone(&self.state);
            Box::pin(async move {
                let id = uuid::Uuid::new_v4().to_string();
                let previous = state.remaining.fetch_sub(1, Ordering::SeqCst);
                if previous == 1 {
                    state.both_generated.send_replace(true);
                }
                wait_true(state.both_generated.subscribe()).await;
                id
            })
        }
    }

    async fn run_identity(
        config: &ServerConfig,
        file_system: Arc<dyn FileSystem>,
        random: Arc<dyn SecureRandom>,
        state: Arc<ConcurrentState>,
    ) -> Result<ServerEnvironmentIdentity, ServerEnvironmentIdPersistenceError> {
        let result = make_identity_with(config, file_system, random).await;
        state.first_initialized.send_replace(true);
        result
    }

    async fn run_concurrent_case(content: Option<&str>) {
        let temp = temp_base_dir("t3-server-environment-concurrent-test-");
        let base_dir = path_string(temp.path());
        let config = make_server_config(&base_dir);
        if let Some(content) = content {
            std::fs::write(&config.environment_id_path, content).expect("seed environment id");
        }
        let state = Arc::new(ConcurrentState::new(config.environment_id_path.clone()));
        let file_system: Arc<dyn FileSystem> = Arc::new(ConcurrentFileSystem {
            state: Arc::clone(&state),
        });
        let random: Arc<dyn SecureRandom> = Arc::new(ConcurrentRandom {
            state: Arc::clone(&state),
        });
        let (first, second) = tokio::join!(
            run_identity(
                &config,
                Arc::clone(&file_system),
                Arc::clone(&random),
                Arc::clone(&state)
            ),
            run_identity(&config, file_system, random, Arc::clone(&state))
        );
        let first = first.expect("first identity");
        let second = second.expect("second identity");
        let persisted = std::fs::read_to_string(&config.environment_id_path).expect("persisted id");
        assert_eq!(first.get_environment_id(), second.get_environment_id());
        assert_eq!(js_trim(&persisted), first.get_environment_id());
    }

    #[tokio::test]
    async fn concurrent_initializers_recover_a_missing_environment_id_file() {
        run_concurrent_case(None).await;
    }

    #[tokio::test]
    async fn concurrent_initializers_recover_an_empty_environment_id_file() {
        run_concurrent_case(Some("")).await;
    }

    #[tokio::test]
    async fn concurrent_initializers_recover_a_whitespace_only_environment_id_file() {
        run_concurrent_case(Some(" \t\n")).await;
    }

    #[tokio::test]
    async fn persists_the_environment_id_across_service_restarts() {
        let temp = temp_base_dir("t3-server-environment-test-");
        let base_dir = path_string(temp.path());
        let config = make_server_config(&base_dir);
        let host = local_host(current_linux_libc());
        let first = make_environment(&config, &host, open_secrets(&config))
            .await
            .get_descriptor();
        let second = make_environment(&config, &host, open_secrets(&config))
            .await
            .get_descriptor();
        assert_eq!(first.environment_id, second.environment_id);
        assert_eq!(
            first.orchestration_protocol_version,
            Some(ORCHESTRATION_PROTOCOL_VERSION)
        );
        let capabilities = second.capabilities;
        assert_eq!(capabilities.repository_identity, Some(Some(true)));
        assert_eq!(capabilities.connection_probe, Some(true));
        assert_eq!(capabilities.attachment_uploads, Some(true));
        assert_eq!(
            capabilities
                .file_attachments
                .as_ref()
                .map(|attachments| attachments.max_upload_bytes.get()),
            Some(50 * 1024 * 1024)
        );
        assert_eq!(capabilities.pull_requests, Some(true));
        assert_eq!(capabilities.required_worktree_bootstrap, Some(true));
        assert_eq!(capabilities.usage_price_overrides, Some(true));
        assert_eq!(capabilities.thread_active_reorder, Some(true));
        assert_eq!(capabilities.thread_title_regeneration, Some(true));
        assert_eq!(capabilities.thread_pull_requests, Some(true));
        assert_eq!(capabilities.thread_pull_request_linking, Some(true));
        assert_eq!(capabilities.server_resolved_command_context, Some(true));
        assert_eq!(capabilities.project_provider_instance_overrides, Some(true));
        assert_eq!(capabilities.agent_activity_publishing, Some(false));
    }

    #[tokio::test]
    async fn reports_agent_activity_publishing_from_the_current_secret_state() {
        let temp = temp_base_dir("t3-server-environment-publish-test-");
        let base_dir = path_string(temp.path());
        let config = make_server_config(&base_dir);
        let secrets = open_secrets(&config);
        let host = local_host(current_linux_libc());
        let environment = make_environment(&config, &host, Arc::clone(&secrets)).await;
        assert_eq!(
            environment
                .get_descriptor()
                .capabilities
                .agent_activity_publishing,
            Some(false)
        );
        secrets
            .set(PUBLISH_AGENT_ACTIVITY_SECRET, b"true")
            .expect("set publishing");
        assert_eq!(
            environment
                .get_descriptor()
                .capabilities
                .agent_activity_publishing,
            Some(false)
        );
        secrets.set(RELAY_URL_SECRET, b"").expect("set relay url");
        secrets
            .set(RELAY_ENVIRONMENT_CREDENTIAL_SECRET, b"credential")
            .expect("set credential");
        assert_eq!(
            environment
                .get_descriptor()
                .capabilities
                .agent_activity_publishing,
            Some(false)
        );
        secrets
            .set(RELAY_URL_SECRET, b"https://relay.example")
            .expect("set relay url");
        assert_eq!(
            environment
                .get_descriptor()
                .capabilities
                .agent_activity_publishing,
            Some(true)
        );
        secrets
            .set(PUBLISH_AGENT_ACTIVITY_SECRET, b"false")
            .expect("set publishing false");
        assert_eq!(
            environment
                .get_descriptor()
                .capabilities
                .agent_activity_publishing,
            Some(false)
        );
    }
}
